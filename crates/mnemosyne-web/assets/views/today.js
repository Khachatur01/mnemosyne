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

const NEW_TYPE_OPTION = "__new__";
const ENTRY_TYPE_SLUG_RE = /^[a-z][a-z0-9_-]{0,47}$/;

function validateNewEntryTypeName(rawValue) {
  const name = String(rawValue || "").trim().toLowerCase();
  if (!name) {
    return { error: "Enter a name for the new entry type." };
  }
  if (!ENTRY_TYPE_SLUG_RE.test(name)) {
    return { error: "Use 1–48 lowercase letters, digits, '-' or '_', starting with a letter." };
  }
  if (name === "index") {
    return { error: "“index” is a reserved type name; choose another." };
  }
  return { name };
}

function renderClarificationSection(cs, openQuestions, onUpdated) {
  const msg = el("div");
  const singleQuestion = openQuestions.length === 1;
  const answers = new Map();

  const pendingCustomTypes = new Map();

  const ensureEntryType = async (newName) => {
    if (!entryTypes().some((t) => t.name === newName)) {
      await api("POST", "/v1/admin/actions", {
        action: "put_entry_type",
        name: newName,
        folder: newName,
        description: `Custom entity type: ${newName}`,
        extractable: true,
        identifiable: true,
        tracked_fields: [],
      });
      state.session = await api("GET", "/v1/session");
      toast("success", `Created entry type “${newName}”.`);
    }
  };

  const submitAnswers = async (btn, explicitAnswers) => {
    setChildren(msg);
    let list;
    let customToCreate = [];
    if (explicitAnswers) {
      list = explicitAnswers;
    } else {
      const merged = new Map(answers);
      for (const [questionId, pending] of pendingCustomTypes.entries()) {
        const check = validateNewEntryTypeName(pending.input.value);
        if (check.error) {
          setChildren(pending.msgHost, notice("error", check.error));
          pending.input.focus();
          return;
        }
        pending.input.value = check.name;
        customToCreate.push(check.name);
        merged.set(questionId, {
          kind: "create_new_entity",
          entry_type: check.name,
          title: pending.mention,
        });
      }
      list = [...merged.entries()].map(([question_id, answer]) => ({ question_id, answer }));
    }
    if (!list.length) {
      setChildren(msg, notice("warning", "Select an answer for at least one question first."));
      return;
    }
    await busy(btn, msg, async () => {
      for (const name of new Set(customToCreate)) {
        await ensureEntryType(name);
      }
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
      const createLabel = kind.expected_type
        ? `Create new ${kind.expected_type} “${kind.mention}”`
        : `Create new “${kind.mention}”`;
      const createBtn = el("button", { type: "button", class: "small" }, createLabel);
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
      typeSelect.append(el("option", { value: NEW_TYPE_OPTION }, "+ New type…"));
      if (!singleQuestion) {
        answers.set(q.question_id, {
          kind: "create_new_entity",
          entry_type: typeSelect.value,
          title: kind.mention,
        });
      }
      const newTypeInput = el("input", {
        type: "text",
        class: "path inline-type-input",
        placeholder: "e.g. protocol, tool, hobby",
        "aria-label": `New entry type name for ${kind.mention}`,
        maxlength: 48,
        spellcheck: "false",
        autocomplete: "off",
        hidden: true,
      });
      const qMsg = el("div");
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
      const syncNewTypeVisibility = () => {
        const isNew = typeSelect.value === NEW_TYPE_OPTION;
        newTypeInput.hidden = !isNew;
        setChildren(qMsg);
        if (isNew) {
          newTypeInput.focus();
        }
      };
      typeSelect.addEventListener("change", () => {
        syncNewTypeVisibility();
        if (typeSelect.value === NEW_TYPE_OPTION) {
          answers.delete(q.question_id);
          pendingCustomTypes.set(q.question_id, {
            input: newTypeInput,
            msgHost: qMsg,
            mention: kind.mention,
          });
          createBtn.classList.add("primary");
          skipBtn.classList.remove("primary");
          return;
        }
        pendingCustomTypes.delete(q.question_id);
        createBtn.classList.add("primary");
        skipBtn.classList.remove("primary");
        answers.set(q.question_id, {
          kind: "create_new_entity",
          entry_type: typeSelect.value,
          title: kind.mention,
        });
      });
      newTypeInput.addEventListener("input", () => {
        setChildren(qMsg);
      });
      newTypeInput.addEventListener("keydown", (event) => {
        if (event.key === "Enter") {
          event.preventDefault();
          createBtn.click();
        }
      });
      createBtn.addEventListener("click", () => {
        if (typeSelect.value !== NEW_TYPE_OPTION) {
          pendingCustomTypes.delete(q.question_id);
          setChildren(qMsg);
          pick(createBtn, {
            kind: "create_new_entity",
            entry_type: typeSelect.value,
            title: kind.mention,
          });
          return;
        }
        const check = validateNewEntryTypeName(newTypeInput.value);
        if (check.error) {
          setChildren(qMsg, notice("error", check.error));
          newTypeInput.focus();
          return;
        }
        const newName = check.name;
        newTypeInput.value = newName;
        busy(createBtn, qMsg, async () => {
          await ensureEntryType(newName);
          pendingCustomTypes.delete(q.question_id);
          const updated = await api("POST", `/v1/changesets/${encodeURIComponent(cs.id)}/resolve`, {
            answers: [
              {
                question_id: q.question_id,
                answer: {
                  kind: "create_new_entity",
                  entry_type: newName,
                  title: kind.mention,
                },
              },
            ],
          });
          toast("success", updated.status === "applied" ? "Resolved and applied." : "Clarification resolved.");
          await onUpdated(updated);
        });
      });
      skipBtn.addEventListener("click", () => {
        pendingCustomTypes.delete(q.question_id);
        setChildren(qMsg);
        pick(skipBtn, { kind: "skip_operation" });
      });
      btnRow.append(typeSelect, newTypeInput, createBtn, skipBtn);
      return el("div", { class: "clarify-box stack-sm" }, el("strong", null, q.prompt), btnRow, qMsg);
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

function opPreviewText(op) {
  const raw =
    op.op === "update_entity"
      ? op.body_append || op.body_replace || ""
      : op.body || "";
  const text = String(raw || "").trim().replace(/\s+/g, " ");
  if (!text) return "";
  return text.length > 120 ? `${text.slice(0, 120)}…` : text;
}

function openEditChangeSetModal(cs, onUpdated) {
  const cloned = JSON.parse(JSON.stringify(cs.operations || []));
  const drafts = cloned.map((op) => ({ op, removed: false, applyEdits: () => op }));
  const msg = el("div");
  const saveBtn = el("button", { type: "submit", class: "primary" }, "Save & Confirm");
  const cancelBtn = el("button", { type: "button" }, "Cancel");

  const opCards = drafts.map((draft, index) => {
    const { op } = draft;
    const desc = describeOp(op);
    const toggleBtn = el("button", { type: "button", class: "small" }, "Remove");
    const fieldsHost = el("div", { class: "stack-sm" });
    const card = el(
      "div",
      { class: "card stack-sm op-edit-card" },
      el(
        "div",
        { class: "row-inline between" },
        el(
          "div",
          { class: "row-inline" },
          badge(desc.tag, "accent"),
          el("strong", null, `${index + 1}. ${desc.text}`),
        ),
        toggleBtn,
      ),
      fieldsHost,
    );

    toggleBtn.addEventListener("click", () => {
      draft.removed = !draft.removed;
      card.classList.toggle("removed", draft.removed);
      toggleBtn.textContent = draft.removed ? "Restore" : "Remove";
    });

    if (op.op === "create_entity" || op.op === "create_note") {
      const typeSelect = entryTypeSelect(op.entry_type, null, {
        "aria-label": `Entry type for operation ${index + 1}`,
      });
      const titleInput = el("input", {
        type: "text",
        value: op.title || "",
        maxlength: 300,
        placeholder: "Title",
      });
      const bodyInput = el("textarea", {
        rows: 4,
        placeholder: "Markdown body (optional)",
      });
      bodyInput.value = op.body || "";
      const sensitiveBox = checkbox("Sensitive (restricts to allow_sensitive providers)", Boolean(op.sensitive));
      setChildren(
        fieldsHost,
        el("div", { class: "row" }, labelled("Type", typeSelect), labelled("Title", titleInput)),
        labelled("Body", bodyInput),
        sensitiveBox.label,
      );
      draft.applyEdits = () => {
        const nextTitle = titleInput.value.trim();
        if (!nextTitle) {
          throw new Error(`Operation ${index + 1}: title cannot be empty.`);
        }
        return {
          ...op,
          entry_type: typeSelect.value,
          title: nextTitle,
          body: bodyInput.value,
          sensitive: sensitiveBox.input.checked,
        };
      };
    } else if (op.op === "update_entity") {
      const targetLabel = cachedEntityTitle(op.target) || op.target;
      const titleInput = el("input", {
        type: "text",
        value: op.title || "",
        maxlength: 300,
        placeholder: "Leave blank to keep existing title",
      });
      const bodyAppendInput = el("textarea", {
        rows: 4,
        placeholder: "Text to append to body (leave blank for none)",
      });
      bodyAppendInput.value = op.body_append || "";
      const hasBodyReplace = op.body_replace !== null && op.body_replace !== undefined;
      const bodyReplaceInput = hasBodyReplace
        ? el("textarea", { rows: 4, placeholder: "Replacement body (leave blank for none)" })
        : null;
      if (bodyReplaceInput) {
        bodyReplaceInput.value = op.body_replace || "";
      }
      setChildren(
        fieldsHost,
        el("div", { class: "hint" }, `Target: ${targetLabel}`),
        labelled("Rename title (optional)", titleInput),
        labelled("Append to body (optional)", bodyAppendInput),
        bodyReplaceInput ? labelled("Replace body (optional)", bodyReplaceInput) : null,
      );
      draft.applyEdits = () => {
        const nextTitle = titleInput.value.trim();
        const nextAppend = bodyAppendInput.value.trim();
        const next = {
          ...op,
          title: nextTitle || null,
          body_append: nextAppend || null,
        };
        if (bodyReplaceInput) {
          const nextReplace = bodyReplaceInput.value.trim();
          next.body_replace = nextReplace || null;
        }
        return next;
      };
    } else if (op.op === "insert_row" || op.op === "update_row") {
      const cellsInput = el("textarea", {
        class: "path",
        rows: 6,
        spellcheck: "false",
        placeholder: "{}",
      });
      cellsInput.value = JSON.stringify(op.cells || {}, null, 2);
      setChildren(
        fieldsHost,
        el("div", { class: "hint" }, `Table: ${op.table}`),
        labelled("Cells (JSON)", cellsInput),
      );
      draft.applyEdits = () => {
        let parsed;
        try {
          parsed = JSON.parse(cellsInput.value);
        } catch (err) {
          throw new Error(`Operation ${index + 1}: invalid cells JSON (${err.message}).`);
        }
        if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
          throw new Error(`Operation ${index + 1}: cells must be a JSON object.`);
        }
        return { ...op, cells: parsed };
      };
    } else if (op.op === "create_trigger") {
      const titleInput = el("input", {
        type: "text",
        value: op.title || "",
        maxlength: 300,
        placeholder: "Trigger title",
      });
      const bodyInput = el("textarea", {
        rows: 3,
        placeholder: "Details (optional)",
      });
      bodyInput.value = op.body || "";
      setChildren(fieldsHost, labelled("Title", titleInput), labelled("Body (optional)", bodyInput));
      draft.applyEdits = () => {
        const nextTitle = titleInput.value.trim();
        if (!nextTitle) {
          throw new Error(`Operation ${index + 1}: title cannot be empty.`);
        }
        const nextBody = bodyInput.value.trim();
        return { ...op, title: nextTitle, body: nextBody || null };
      };
    } else {
      const rawInput = el("textarea", {
        class: "path",
        rows: 6,
        spellcheck: "false",
      });
      rawInput.value = JSON.stringify(op, null, 2);
      setChildren(fieldsHost, labelled("Operation (JSON)", rawInput));
      draft.applyEdits = () => {
        try {
          return JSON.parse(rawInput.value);
        } catch (err) {
          throw new Error(`Operation ${index + 1}: invalid JSON (${err.message}).`);
        }
      };
    }

    return card;
  });

  const form = el(
    "form",
    {
      class: "stack",
      onsubmit: (event) => {
        event.preventDefault();
        setChildren(msg);
        const kept = drafts.filter((draft) => !draft.removed);
        if (!kept.length) {
          setChildren(
            msg,
            notice("warning", "At least one operation is required; use Discard to drop the whole ChangeSet."),
          );
          return;
        }
        busy(saveBtn, msg, async () => {
          const editedOperations = kept.map((draft) => draft.applyEdits());
          const updated = await api("POST", `/v1/changesets/${encodeURIComponent(cs.id)}/commit`, {
            edited_operations: editedOperations,
          });
          modal.close();
          toast("success", "Edited ChangeSet applied.");
          await onUpdated(updated);
        });
      },
    },
    el("div", { class: "stack-sm" }, ...opCards),
    msg,
    el("div", { class: "actions end" }, cancelBtn, saveBtn),
  );

  const modal = openModal({
    title: `Edit ChangeSet — ${cs.summary || cs.id}`,
    body: form,
    wide: true,
  });
  cancelBtn.addEventListener("click", () => modal.close());
}

export function renderChangeSetCard(cs, onUpdated) {
  const msg = el("div");
  const openQuestions = (cs.clarifications || []).filter((q) => !q.answer);
  const ops = (cs.operations || []).map((op) => {
    const d = describeOp(op);
    const preview = opPreviewText(op);
    return el(
      "li",
      { class: "op-item" },
      badge(d.tag, "accent"),
      el("span", null, d.text),
      preview ? el("div", { class: "hint op-preview" }, preview) : null,
    );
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
    const editBtn = el("button", { type: "button", class: "small" }, "Edit…");
    editBtn.addEventListener("click", () => openEditChangeSetModal(cs, onUpdated));
    const discardBtn = el("button", { type: "button", class: "small danger" }, "Discard");
    discardBtn.addEventListener("click", () =>
      busy(discardBtn, msg, async () => {
        const updated = await api("POST", `/v1/changesets/${encodeURIComponent(cs.id)}/reject`, {});
        toast("success", "ChangeSet discarded.");
        await onUpdated(updated);
      }),
    );
    actions.push(confirmBtn, editBtn, discardBtn);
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

  const pollQueuedJob = (jobId) => {
    let attempts = 0;
    const maxAttempts = 40;
    const tick = async () => {
      attempts += 1;
      if (!statusArea.isConnected) {
        return;
      }
      try {
        const job = await api("GET", `/v1/capture/jobs/${encodeURIComponent(jobId)}`);
        if (!statusArea.isConnected) {
          return;
        }
        if (job.state === "done") {
          setChildren(statusArea);
          toast("success", "Capture finished.");
          await onCaptured();
          return;
        }
        if (job.state === "failed" || job.state === "cancelled") {
          setChildren(
            statusArea,
            notice("error", job.error || `Capture ${job.state}.`),
          );
          return;
        }
      } catch {
        // Keep polling briefly across transient errors.
      }
      if (attempts < maxAttempts && statusArea.isConnected) {
        setTimeout(tick, 2500);
      }
    };
    setTimeout(tick, 2500);
  };

  const submitCapture = async () => {
    const content = textarea.value.trim();
    if (!content && !attachedRefs.length) {
      setChildren(statusArea, notice("warning", "Write a note or attach a file first."));
      return;
    }
    if (attachedRefs.length === 0 && !sensitive) {
      await busy(captureBtn, statusArea, async () => {
        const job = await api("POST", "/v1/capture/batch", {
          source_kind: "web",
          source_reference: `quick-capture-${localToday()}`,
          format: "text",
          content,
          force: true,
        });
        textarea.value = "";
        autoResize();
        setChildren(
          statusArea,
          notice(
            "info",
            "Queued for background capture. It will appear below once extracted. ",
            el("a", { href: "#/jobs" }, "View Capture Jobs"),
          ),
        );
        pollQueuedJob(job.job_id);
      });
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
      setChildren(statusArea, spinnerNotice("Extracting with model…"));
      const cs = await api("POST", "/v1/capture", body);
      setChildren(statusArea);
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
