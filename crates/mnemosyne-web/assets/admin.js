// Mnemosyne web UI: the administration section, for admins only. Every change
// goes through `POST api/v1/admin/actions` and takes effect at once on the
// server. Builds on the helpers in app.js; like it, adds all text through
// `element()` and never through `innerHTML`.
//
// Forms offer only what the server would accept: choices come from the
// server's own catalog (adapters, roles, entry types, operations), fields an
// option does not take are hidden, and actions that would be refused are
// disabled with the reason next to them. The server checks everything again.
"use strict";

const ADMIN_TABS = [
  ["spaces", "Spaces"],
  ["people", "People"],
  ["roles", "Roles"],
  ["tokens", "Tokens"],
  ["types", "Entry types"],
  ["models", "Models"],
  ["reminders", "Reminders"],
  ["general", "General"],
  ["history", "History"],
];

const OPERATION_HINTS = {
  search: "search entries",
  read: "read entries",
  list_commitments: "list commitments",
  write_inbox: "propose entries and ingest",
  review_inbox: "review the inbox",
  update_commitment: "complete commitments",
  manage_space: "manage a space",
  manage_notifications: "own reminder settings (users only)",
  administer: "administer the server (admins only)",
};

const TOKEN_PRESETS = {
  user: ["search", "read", "list_commitments", "write_inbox", "review_inbox", "update_commitment", "manage_notifications"],
  agent: ["search", "read", "list_commitments", "write_inbox"],
  reader: ["search", "read", "list_commitments", "manage_notifications"],
};

const TASK_HINTS = {
  chat: "Reads text from ordinary spaces: extracts entries from ingested sources and checks proposals for duplicates and contradictions.",
  private_chat: "The same work for spaces marked private. Never borrows another route's models, so list only models you trust with private text (typically local ones). Without it, ingest into private spaces is refused.",
  embed: "Vectors for ordinary spaces: search by meaning and near-duplicate detection. Changing it re-indexes those spaces.",
  private_embed: "Vectors for spaces marked private. Without it, private spaces get no vectors and search there matches words only.",
};

const adminState = { issuedToken: null };

// ---------------------------------------------------------------------------
// Plumbing

async function administer(action) {
  const outcome = await api("POST", "/v1/admin/actions", action);
  setFlash(
    "success",
    outcome.revision ? `${outcome.summary}. Configuration revision ${outcome.revision}.` : `${outcome.summary}.`,
  );
  if (outcome.issued_token) {
    adminState.issuedToken = outcome.issued_token;
  }
  // Spaces, types and permissions may have changed for the signed-in admin too.
  state.session = await api("GET", "/v1/session");
  render();
  return outcome;
}

/** A form whose submit runs `buildAction()` and sends the result. */
function actionForm(attributes, buildAction, submitText, ...fields) {
  const messageArea = element("div");
  const submit = element("button", { type: "submit", class: "primary" }, submitText);
  const form = element(
    "form",
    {
      ...attributes,
      onsubmit: (event) => {
        event.preventDefault();
        busy(submit, messageArea, async () => {
          const action = await buildAction();
          if (action) {
            await administer(action);
          }
        });
      },
    },
    ...fields,
    element("div", { class: "actions" }, submit),
    messageArea,
  );
  form.submitButton = submit;
  return form;
}

/**
 * A small button that sends one action, optionally after a confirmation.
 * With `blockedBecause`, the button is disabled and says why.
 */
function actionButton(text, action, options) {
  const settings = options || {};
  const button = element(
    "button",
    {
      type: "button",
      class: settings.tone ? `small ${settings.tone}` : "small",
      disabled: Boolean(settings.blockedBecause),
      title: settings.blockedBecause || null,
    },
    text,
  );
  button.addEventListener("click", () => {
    if (settings.confirm && !confirm(settings.confirm)) {
      return;
    }
    busy(button, settings.messageArea, () => administer(action));
  });
  if (!settings.blockedBecause) {
    return button;
  }
  return element("span", { class: "row-inline" }, button, element("span", { class: "hint" }, settings.blockedBecause));
}

function textInput(value, attributes) {
  return element("input", { type: "text", value: value || "", ...attributes });
}

function numberInput(value, attributes) {
  return element("input", { type: "number", value: value === undefined || value === null ? "" : String(value), ...attributes });
}

function optionalNumber(input) {
  return input.value.trim() === "" ? null : Number(input.value);
}

function secretInput(stored, placeholder) {
  return element("input", {
    type: "password",
    autocomplete: "new-password",
    spellcheck: "false",
    placeholder: stored ? "Stored. Type to replace it." : placeholder || "Not set",
  });
}

/** `{"set": value}` when a new secret was typed, `"clear"` when asked, else nothing. */
function secretUpdate(input, clearBox) {
  if (clearBox && clearBox.input.checked) {
    return "clear";
  }
  return input.value.trim() ? { set: input.value.trim() } : undefined;
}

function copyButton(text) {
  const button = element("button", { type: "button", class: "small" }, "Copy");
  button.addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText(text);
      button.textContent = "Copied";
    } catch {
      button.textContent = "Select and copy it";
    }
  });
  return button;
}

function issuedTokenNotice() {
  const issued = adminState.issuedToken;
  if (!issued) {
    return null;
  }
  const dismiss = element("button", { type: "button", class: "small" }, "I saved it");
  const box = notice(
    "warning",
    element("strong", null, `Secret for token “${issued.token_id}”. `),
    "It is shown only now; the server keeps only its hash.",
    element("pre", null, element("code", { class: "secret" }, issued.secret)),
    element("div", { class: "actions" }, copyButton(issued.secret), dismiss),
  );
  dismiss.addEventListener("click", () => {
    adminState.issuedToken = null;
    box.remove();
  });
  return box;
}

function findPrincipal(overview, principalId) {
  return overview.principals.find((principal) => principal.principal_id === principalId);
}

function principalOptions(principals) {
  return principals.map((principal) => [principal.principal_id, `${principal.display_name} (${principal.principal_id})`]);
}

/** Roles a principal may hold: agents never own a space. */
function roleOptions(overview, principal) {
  return overview.roles
    .filter((role) => !(role.name === "owner" && principal && principal.kind === "agent"))
    .map((role) => [role.name, `${role.name} — ${role.description}`]);
}

function adminCount(overview) {
  return overview.principals.filter((principal) => principal.admin && principal.kind === "user").length;
}

function ownerCount(overview, spaceId) {
  return overview.memberships.filter((membership) => membership.space_id === spaceId && membership.role === "owner").length;
}

function fieldset(legend, ...children) {
  return element("fieldset", null, element("legend", null, legend), ...children);
}

const IDENTIFIER_PATTERN = "[a-z0-9][a-z0-9._\\-]*";
const IDENTIFIER_HINT = "Lowercase letters, digits, “.”, “_” or “-”.";

// ---------------------------------------------------------------------------
// Spaces

function spacesTab(overview) {
  const parts = [];
  if (!overview.settings.spaces.length) {
    parts.push(notice("info", "No spaces yet. Add one below; each space is its own git repository."));
  }
  parts.push(pagedList(overview.settings.spaces, (space) => {
    const messageArea = element("div");
    const members = overview.memberships.filter((membership) => membership.space_id === space.id);
    const owners = ownerCount(overview, space.id);
    const memberRow = (membership) => {
      const principal = findPrincipal(overview, membership.principal_id);
      const soleOwner = membership.role === "owner" && owners === 1;
      const roles = select(roleOptions(overview, principal), membership.role, {
        "aria-label": `Role of ${membership.principal_id}`,
        disabled: soleOwner,
        title: soleOwner ? "The only owner; make someone else owner first." : null,
      });
      roles.addEventListener("change", () =>
        busy(roles, messageArea, () =>
          administer({ action: "set_membership", space_id: space.id, principal_id: membership.principal_id, role: roles.value }),
        ),
      );
      return element(
        "li",
        { class: "row-inline" },
        element("span", null, principal ? principal.display_name : membership.principal_id, " ", element("span", { class: "path" }, membership.principal_id)),
        roles,
        actionButton("Remove", { action: "remove_membership", space_id: space.id, principal_id: membership.principal_id }, {
          tone: "danger",
          messageArea,
          blockedBecause: soleOwner ? "only owner" : null,
        }),
      );
    };

    const candidates = overview.principals.filter((principal) => !members.some((member) => member.principal_id === principal.principal_id));
    const newMember = select(principalOptions(candidates), candidates.length ? candidates[0].principal_id : "", { "aria-label": "Person" });
    const newRole = element("select", { "aria-label": "Role" });
    const syncNewRole = () => {
      const principal = findPrincipal(overview, newMember.value);
      const preferred = principal && principal.kind === "agent" ? "agent-only" : "editor";
      newRole.replaceChildren(
        ...roleOptions(overview, principal).map(([value, text]) => element("option", { value, selected: value === preferred }, text)),
      );
    };
    newMember.addEventListener("change", syncNewRole);
    syncNewRole();
    const addMember = actionForm(
      { class: "row-inline" },
      () => ({ action: "set_membership", space_id: space.id, principal_id: newMember.value, role: newRole.value }),
      "Add member",
      newMember,
      newRole,
    );

    const isPrivate = checkbox("Private: its text reaches only the private_chat and private_embed models", space.private);
    const ownerNames = listEditor(space.owner_names, "A name the owner goes by", "Add name");
    const editForm = actionForm(
      { class: "stack" },
      () => ({
        action: "put_space",
        space_id: space.id,
        private: isPrivate.input.checked,
        owner_names: ownerNames.values(),
      }),
      "Save",
      isPrivate.label,
      labelled("Owner names", ownerNames.element, "Used to tell the owner's statements from other people's."),
    );

    return (
      element(
        "article",
        { class: "card" },
        element("h3", null, space.id),
        element(
          "div",
          { class: "meta" },
          element("span", { class: "path" }, space.path),
          space.private ? badge("private", "warning") : null,
          badge(`${members.length} member${members.length === 1 ? "" : "s"}`),
        ),
        members.length
          ? pagedList(members, memberRow, { tag: "ul", attributes: { class: "plain" }, size: 10 })
          : element("p", { class: "hint" }, "No members: nobody can read this space."),
        candidates.length ? addMember : null,
        messageArea,
        details("Settings", false, editForm),
        details("Restructure", false, restructurePanel(overview, space)),
        element(
          "div",
          { class: "actions" },
          actionButton("Remove space", { action: "remove_space", space_id: space.id }, {
            tone: "danger",
            messageArea,
            confirm: `Remove “${space.id}”? Its memberships end; the repository stays at ${space.path}.`,
          }),
        ),
      )
    );
  }));

  const spaceId = textInput("", { required: true, placeholder: "family", pattern: "[a-z0-9][a-z0-9_\\-]*", maxlength: 64 });
  const path = textInput("", { class: "path", placeholder: `${overview.spaces_dir}/<id>`, pattern: "/.*" });
  const isPrivate = checkbox("Private: its text reaches only the private_chat and private_embed models", false);
  const ownerNames = listEditor([], "A name the owner goes by", "Add name");
  const users = overview.principals.filter((principal) => principal.kind === "user");
  const owner = select(principalOptions(users), state.session.principal.principal_id);
  parts.push(
    sectionCard(
      "Add a space",
      "Creates a git repository (or adopts an existing one at the path) and makes the chosen person its owner.",
      actionForm(
        { class: "stack" },
        () => ({
          action: "put_space",
          space_id: spaceId.value.trim(),
          path: path.value.trim() || null,
          private: isPrivate.input.checked,
          owner_names: ownerNames.values(),
          owner: owner.value,
        }),
        "Add space",
        element("div", { class: "row" }, labelled("Id", spaceId, "Lowercase letters, digits, “_” and “-”."), labelled("Owner", owner)),
        labelled("Repository path", path, "Absolute, or relative to the state directory; leave empty for spaces/<id>."),
        labelled("Owner names", ownerNames.element),
        isPrivate.label,
      ),
    ),
  );
  return parts;
}

// ---------------------------------------------------------------------------
// Restructuring a space

const SPACE_ID_PATTERN = "[a-z0-9][a-z0-9_\\-]*";

/** Rename, and move entries out: each rewrites the links that lead to what changes, in every space. */
function restructurePanel(overview, space) {
  const otherSpaces = overview.settings.spaces.filter((candidate) => candidate.id !== space.id);

  const newId = textInput("", { required: true, pattern: SPACE_ID_PATTERN, maxlength: 64, placeholder: "household", "aria-label": "New id" });
  newId.addEventListener("input", () => {
    const taken = overview.settings.spaces.some((candidate) => candidate.id === newId.value.trim());
    newId.setCustomValidity(taken ? "A space with this id exists" : "");
  });
  const rename = actionForm(
    { class: "stack" },
    () => {
      const target = newId.value.trim();
      return confirm(
        `Rename “${space.id}” to “${target}”? Links to it in every space, its folder, members, tokens, reminders and settings follow. Bookmarks, chat links, scripts and agent prompts that name “${space.id}” do not.`,
      )
        ? { action: "rename_space", space_id: space.id, new_id: target }
        : null;
    },
    "Rename space",
    labelled("New id", newId, "Lowercase letters, digits, “-” or “_”."),
  );

  const parts = [element("h4", null, "Rename"), rename, element("h4", null, "Move entries to another space")];
  if (!otherSpaces.length) {
    parts.push(element("p", { class: "hint" }, "Add another space to move entries into."));
  } else if (!mayInSpace(space.id, "read")) {
    parts.push(element("p", { class: "hint" }, "To choose entries, make yourself a member who may read this space."));
  } else {
    parts.push(moveEntriesForm(space, otherSpaces));
  }
  return element("div", { class: "stack" }, ...parts);
}

/** Pick entries (filter by folder or title) and the space they move to. */
function moveEntriesForm(space, otherSpaces) {
  const target = select(otherSpaces.map((candidate) => [candidate.id, candidate.id]), otherSpaces[0].id, { "aria-label": "Move to" });
  const filter = element("input", { type: "search", placeholder: "Filter by folder or title, such as people/", "aria-label": "Filter entries" });
  const listArea = element("div");
  const chosen = new Set();
  const count = element("span", { class: "hint" }, "No entries chosen.");
  let entries = [];
  const showCount = () => {
    count.textContent = chosen.size ? `${chosen.size} entr${chosen.size === 1 ? "y" : "ies"} chosen.` : "No entries chosen.";
  };
  const showList = () => {
    const needle = filter.value.trim().toLowerCase();
    const shown = entries.filter((entry) => !needle || `${entry.path} ${entry.title || ""}`.toLowerCase().includes(needle));
    const selectShown = element("button", {
      type: "button",
      class: "small",
      onclick: () => {
        for (const entry of shown) {
          chosen.add(entry.path);
        }
        showCount();
        showList();
      },
    }, `Choose all ${shown.length} shown`);
    const clear = element("button", {
      type: "button",
      class: "small",
      onclick: () => {
        chosen.clear();
        showCount();
        showList();
      },
    }, "Clear");
    listArea.replaceChildren(
      element("div", { class: "actions" }, selectShown, clear),
      pagedList(
        shown,
        (entry) => {
          const box = checkbox("", chosen.has(entry.path));
          box.input.addEventListener("change", () => {
            if (box.input.checked) {
              chosen.add(entry.path);
            } else {
              chosen.delete(entry.path);
            }
            showCount();
          });
          box.label.append(element("span", { class: "path" }, entry.path), entry.title ? ` — ${entry.title}` : "");
          return element("li", null, box.label);
        },
        { tag: "ul", attributes: { class: "plain" }, size: 15 },
      ),
    );
  };
  filter.addEventListener("input", showList);
  // The entry list loads when asked for, not for every space card at once.
  const load = element("button", {
    type: "button",
    class: "small",
    onclick: () => {
      listArea.replaceChildren(element("p", { class: "hint" }, "Loading entries…"));
      api("GET", `/v1/graph?spaces=${encodeURIComponent(space.id)}&include_inbox=true&include_archived=true`)
        .then((graph) => {
          entries = graph.nodes.filter((node) => !node.missing && node.path !== "index.md");
          showList();
        })
        .catch((error) => listArea.replaceChildren(errorNotice(error)));
    },
  }, "Choose entries…");
  listArea.append(load);

  return actionForm(
    { class: "stack" },
    () => {
      if (!chosen.size) {
        throw new Error("Choose at least one entry.");
      }
      return confirm(`Move ${chosen.size} entr${chosen.size === 1 ? "y" : "ies"} from “${space.id}” to “${target.value}”? Links to them in every space are rewritten, and their reminders follow.`)
        ? { action: "move_entries", from: space.id, to: target.value, paths: [...chosen] }
        : null;
    },
    "Move entries",
    labelled("Move to", target, "Entries keep their paths; the target must not have them already."),
    filter,
    listArea,
    count,
  );
}

// ---------------------------------------------------------------------------
// People

function principalForm(overview, principal) {
  const isNew = !principal;
  const principalId = textInput(principal ? principal.principal_id : "", {
    required: true,
    placeholder: "anna",
    pattern: IDENTIFIER_PATTERN,
    maxlength: 64,
    readonly: !isNew,
  });
  const displayName = textInput(principal ? principal.display_name : "", { required: true, maxlength: 300 });
  const kind = select([["user", "User (a person)"], ["agent", "Agent (an AI client)"]], principal ? principal.kind : "user", { disabled: !isNew });
  const admin = checkbox("Admin: may change configuration and access", principal ? principal.admin : false);
  const adminHint = element("span", { class: "hint" });
  // Agents cannot be admins, and the last admin stays an admin.
  const syncAdmin = () => {
    const lastAdmin = principal && principal.admin && adminCount(overview) === 1;
    if (kind.value === "agent") {
      admin.input.checked = false;
      admin.input.disabled = true;
      adminHint.textContent = "Agents cannot be admins.";
    } else if (lastAdmin) {
      admin.input.checked = true;
      admin.input.disabled = true;
      adminHint.textContent = "The last admin; make someone else admin first.";
    } else {
      admin.input.disabled = false;
      adminHint.textContent = "";
    }
  };
  // An agent may work for one user: it then manages that user's reminders.
  const users = overview.principals.filter((candidate) => candidate.kind === "user");
  const worksFor = select(
    [["", "Nobody"], ...users.map((user) => [user.principal_id, `${user.display_name} (${user.principal_id})`])],
    principal ? overview.agent_owners[principal.principal_id] || "" : "",
    { "aria-label": "Works for" },
  );
  const worksForLabel = labelled("Works for", worksFor, "It may then set and manage this person's reminders (never their settings).");
  const syncKind = () => {
    syncAdmin();
    worksForLabel.hidden = kind.value !== "agent";
  };
  kind.addEventListener("change", syncKind);
  syncKind();
  return actionForm(
    { class: "stack" },
    () => {
      const action = {
        action: "put_principal",
        principal_id: principalId.value.trim(),
        display_name: displayName.value.trim(),
        kind: kind.value,
        admin: admin.input.checked,
      };
      if (kind.value === "agent" && worksFor.value) {
        action.acts_for = worksFor.value;
      }
      return action;
    },
    isNew ? "Add" : "Save",
    element(
      "div",
      { class: "row" },
      labelled("Id", principalId, isNew ? `${IDENTIFIER_HINT} Used in git history and the audit log.` : "Ids do not change."),
      labelled("Display name", displayName),
      labelled("Kind", kind),
    ),
    element("div", { class: "row-inline" }, admin.label, adminHint),
    worksForLabel,
  );
}

function peopleTab(overview) {
  const parts = [];
  parts.push(pagedList(overview.principals, (principal) => {
    const messageArea = element("div");
    const memberships = overview.memberships.filter((membership) => membership.principal_id === principal.principal_id);
    const tokens = overview.tokens.filter((token) => token.principal_id === principal.principal_id && !token.revoked_at);
    const isMe = principal.principal_id === state.session.principal.principal_id;
    const lastAdmin = principal.admin && adminCount(overview) === 1;
    const soleOwnerOf = memberships.filter((membership) => membership.role === "owner" && ownerCount(overview, membership.space_id) === 1);
    let blockedBecause = null;
    if (isMe) {
      blockedBecause = "you cannot remove yourself";
    } else if (lastAdmin) {
      blockedBecause = "the last admin";
    }
    return (
      element(
        "article",
        { class: "card" },
        element("h3", null, principal.display_name, " ", element("span", { class: "path" }, principal.principal_id)),
        element(
          "div",
          { class: "meta" },
          badge(principal.kind, principal.kind === "agent" ? "" : "accent"),
          principal.admin ? badge("admin", "warning") : null,
          overview.agent_owners[principal.principal_id] ? element("span", null, `works for ${overview.agent_owners[principal.principal_id]}`) : null,
          isMe ? badge("you", "success") : null,
          element("span", null, memberships.length ? memberships.map((membership) => `${membership.space_id} (${membership.role})`).join(", ") : "no spaces"),
          element("span", null, `${tokens.length} active token${tokens.length === 1 ? "" : "s"}`),
        ),
        messageArea,
        details("Edit", false, principalForm(overview, principal)),
        element(
          "div",
          { class: "actions" },
          actionButton("Remove", { action: "remove_principal", principal_id: principal.principal_id }, {
            tone: "danger",
            messageArea,
            blockedBecause,
            confirm: `Remove ${principal.display_name}? Their memberships end and their tokens are revoked.${
              soleOwnerOf.length ? ` They are the only owner of ${soleOwnerOf.map((membership) => membership.space_id).join(", ")}.` : ""
            }`,
          }),
        ),
      )
    );
  }));
  parts.push(sectionCard("Add a person or agent", "Then give them a role in a space (Spaces) and a token (Tokens).", principalForm(overview, null)));
  return parts;
}

// ---------------------------------------------------------------------------
// Roles

function roleForm(overview, role) {
  const isNew = !role;
  const name = textInput(role ? role.name : "", {
    required: true,
    placeholder: "reviewer",
    pattern: "[a-z][a-z0-9_\\-]*",
    maxlength: 64,
    readonly: !isNew,
  });
  const description = textInput(role ? role.description : "", { required: true, maxlength: 300, placeholder: "What people with this role do" });
  const boxes = overview.catalog.space_operations.map((operation) => ({
    operation,
    ...checkbox(`${operation} — ${OPERATION_HINTS[operation] || ""}`, role ? role.operations.includes(operation) : false),
  }));
  const form = actionForm(
    { class: "stack" },
    () => ({
      action: "put_role",
      name: name.value.trim(),
      description: description.value.trim(),
      operations: boxes.filter((box) => box.input.checked).map((box) => box.operation),
    }),
    isNew ? "Add role" : "Save role",
    element("div", { class: "row" }, labelled("Name", name, isNew ? "Lowercase; starts with a letter." : "Names do not change."), labelled("Description", description)),
    fieldset("Grants, inside each space it is held", element("div", { class: "stack" }, boxes.map((box) => box.label))),
  );
  // A role must grant something.
  const sync = () => {
    form.submitButton.disabled = !boxes.some((box) => box.input.checked);
  };
  for (const box of boxes) {
    box.input.addEventListener("change", sync);
  }
  sync();
  return form;
}

function rolesTab(overview) {
  const parts = [
    element(
      "p",
      { class: "hint" },
      "A role is what a person may do inside a space. A token may narrow it further, never widen it. Personal settings and administration are granted on tokens, not roles.",
    ),
  ];
  parts.push(pagedList(overview.roles, (role) => {
    const messageArea = element("div");
    const holders = overview.memberships.filter((membership) => membership.role === role.name).length;
    return (
      element(
        "article",
        { class: "card" },
        element("h3", null, role.name, " ", role.builtin ? badge("built in", "accent") : null),
        element("p", { class: "snippet" }, role.description),
        element("div", { class: "meta" }, role.operations.map((operation) => badge(operation)), element("span", null, `held ${holders} time${holders === 1 ? "" : "s"}`)),
        messageArea,
        role.builtin
          ? element("p", { class: "hint" }, "Built in: grants every operation inside a space and cannot change.")
          : [
              details("Edit", false, roleForm(overview, role)),
              element(
                "div",
                { class: "actions" },
                actionButton("Remove role", { action: "remove_role", name: role.name }, {
                  tone: "danger",
                  messageArea,
                  blockedBecause: holders ? `held by ${holders}; reassign them first` : null,
                  confirm: `Remove role “${role.name}”?`,
                }),
              ),
            ],
      )
    );
  }));
  parts.push(sectionCard("Add a role", null, roleForm(overview, null)));
  return parts;
}

// ---------------------------------------------------------------------------
// Tokens

function tokensTab(overview) {
  const parts = [issuedTokenNotice()];
  const active = overview.tokens.filter((token) => !token.revoked_at);
  const revoked = overview.tokens.filter((token) => token.revoked_at);
  const tokenCard = (token) => {
    const messageArea = element("div");
    const isCurrent = token.token_id === state.session.token_id;
    return element(
      "article",
      { class: "card" },
      element("h3", null, token.token_id, " ", element("span", { class: "hint" }, `for ${token.principal_id}`)),
      element(
        "div",
        { class: "meta" },
        token.revoked_at ? badge(`revoked ${formatTimestamp(token.revoked_at)}`, "danger") : badge("active", "success"),
        isCurrent ? badge("this session", "accent") : null,
        element("span", null, token.all_spaces ? "all spaces" : token.allowed_spaces.join(", ")),
        element("span", null, `created ${formatTimestamp(token.created_at)}`),
      ),
      token.description ? element("p", { class: "snippet" }, token.description) : null,
      element("div", { class: "meta" }, token.allowed_operations.map((operation) => badge(operation, operation === "administer" ? "warning" : ""))),
      messageArea,
      token.revoked_at
        ? null
        : element(
            "div",
            { class: "actions" },
            actionButton("Revoke", { action: "revoke_token", token_id: token.token_id }, {
              tone: "danger",
              messageArea,
              blockedBecause: isCurrent ? "the token you are signed in with" : null,
              confirm: `Revoke token “${token.token_id}”? Anything using it stops working.`,
            }),
          ),
    );
  };
  parts.push(pagedList(active, tokenCard));

  const principal = select(principalOptions(overview.principals), overview.principals.length ? overview.principals[0].principal_id : "");
  const tokenId = textInput("", { placeholder: "Generated if empty", pattern: IDENTIFIER_PATTERN, maxlength: 64 });
  const description = textInput("", { placeholder: "Laptop CLI, coding agent over MCP, …", maxlength: 300 });
  const allSpaces = checkbox("All spaces this principal is a member of, including future ones", true);
  const spaceBoxes = overview.settings.spaces.map((space) => ({ spaceId: space.id, ...checkbox(space.id, false) }));
  const spacePicker = element("div", { class: "choices" }, spaceBoxes.map((box) => box.label));
  const operationBoxes = overview.catalog.operations.map((operation) => ({
    operation,
    ...checkbox(`${operation} — ${OPERATION_HINTS[operation] || ""}`, TOKEN_PRESETS.user.includes(operation)),
  }));
  const problem = element("p", { class: "hint" });
  let sync = () => {};
  const presetButtons = [
    ["user", "Person"],
    ["agent", "AI agent"],
    ["reader", "Read only"],
    ["admin", "Everything"],
  ].map(([name, text]) => {
    const button = element("button", { type: "button", class: "small" }, text);
    button.addEventListener("click", () => {
      for (const box of operationBoxes) {
        if (!box.input.disabled) {
          box.input.checked = name === "admin" || TOKEN_PRESETS[name].includes(box.operation);
        }
      }
      sync();
    });
    return button;
  });

  const form = actionForm(
    { class: "stack" },
    () => ({
      action: "issue_token",
      principal_id: principal.value,
      token_id: tokenId.value.trim() || null,
      description: description.value.trim() || null,
      all_spaces: allSpaces.input.checked,
      spaces: allSpaces.input.checked ? [] : spaceBoxes.filter((box) => box.input.checked).map((box) => box.spaceId),
      operations: operationBoxes.filter((box) => box.input.checked).map((box) => box.operation),
    }),
    "Issue token",
    element("div", { class: "row" }, labelled("For", principal), labelled("Token id", tokenId), labelled("Description", description)),
    fieldset("Spaces", allSpaces.label, spacePicker),
    fieldset("Operations", element("div", { class: "actions" }, presetButtons), element("div", { class: "stack" }, operationBoxes.map((box) => box.label))),
    problem,
  );

  // Operations the holder could never use are unavailable; the button waits
  // for at least one operation and a space choice.
  sync = () => {
    const holder = findPrincipal(overview, principal.value);
    for (const box of operationBoxes) {
      const unusable =
        (box.operation === "manage_notifications" && holder && holder.kind === "agent" && !overview.agent_owners[holder.principal_id]) ||
        (box.operation === "administer" && !(holder && holder.kind === "user" && holder.admin));
      box.input.disabled = unusable;
      if (unusable) {
        box.input.checked = false;
      }
    }
    spacePicker.hidden = allSpaces.input.checked;
    const hasOperation = operationBoxes.some((box) => box.input.checked);
    const hasScope = allSpaces.input.checked || spaceBoxes.some((box) => box.input.checked);
    form.submitButton.disabled = !principal.value || !hasOperation || !hasScope;
    if (!principal.value) {
      problem.textContent = "Add a person or agent first.";
    } else if (!hasOperation) {
      problem.textContent = "Choose at least one operation.";
    } else if (!hasScope) {
      problem.textContent = "Choose spaces, or all spaces.";
    } else {
      problem.textContent = "";
    }
  };
  principal.addEventListener("change", () => {
    const holder = findPrincipal(overview, principal.value);
    for (const box of operationBoxes) {
      box.input.checked = TOKEN_PRESETS[holder && holder.kind === "agent" ? "agent" : "user"].includes(box.operation);
    }
    sync();
  });
  for (const control of [allSpaces.input, ...spaceBoxes.map((box) => box.input), ...operationBoxes.map((box) => box.input)]) {
    control.addEventListener("change", sync);
  }
  sync();

  parts.push(
    sectionCard(
      "Issue a token",
      "A token signs in the web UI, the CLI or an MCP client. What it may do is the overlap of its operations and the holder's role in each space.",
      form,
    ),
  );
  if (revoked.length) {
    parts.push(details(`Revoked tokens (${revoked.length})`, false, pagedList(revoked, tokenCard)));
  }
  return parts;
}

// ---------------------------------------------------------------------------
// Entry types

function entryTypeForm(definition) {
  const isNew = !definition;
  const name = textInput(definition ? definition.name : "", { required: true, placeholder: "howto", pattern: IDENTIFIER_PATTERN, maxlength: 64, readonly: !isNew });
  const folder = textInput(definition ? definition.folder : "", { required: true, placeholder: "howtos", pattern: IDENTIFIER_PATTERN, maxlength: 64 });
  const description = textInput(definition ? definition.description : "", {
    required: true,
    maxlength: 300,
    placeholder: "Step-by-step instructions for recurring tasks",
  });
  const dueDates = checkbox("Due dates: entries can have a due date and an assignee, be completed, and get reminders", definition ? definition.due_dates : false);
  const extractable = checkbox("Extractable: extraction from sources may propose this type", definition ? definition.extractable : true);
  const schedules = checkbox("Schedules: entries can carry a repeating reminder (such as every Saturday at 9:00)", definition ? definition.schedules : false);
  // Folders the service reserves are never accepted.
  folder.addEventListener("input", () => {
    folder.setCustomValidity(["inbox", "archive"].includes(folder.value.trim()) ? "inbox and archive are reserved" : "");
  });
  return actionForm(
    { class: "stack" },
    () => ({
      action: "put_entry_type",
      name: name.value.trim(),
      folder: folder.value.trim(),
      description: description.value.trim(),
      due_dates: dueDates.input.checked,
      extractable: extractable.input.checked,
      schedules: schedules.input.checked,
    }),
    isNew ? "Add type" : "Save type",
    element("div", { class: "row" }, labelled("Name", name, isNew ? IDENTIFIER_HINT : "Names do not change."), labelled("Folder", folder, "Accepted entries go here; not inbox or archive.")),
    labelled("Description", description, "Shown to people, and to the model when it extracts entries."),
    dueDates.label,
    extractable.label,
    schedules.label,
  );
}

function typesTab(overview) {
  const types = overview.settings.types;
  const parts = [
    element(
      "p",
      { class: "hint" },
      "Every type can be changed or removed. What the service does differently follows each type's options: types with due dates get reminders and appear under Commitments; only extractable types are proposed by extraction. Removing a type keeps existing entries, but new ones cannot use it.",
    ),
  ];
  parts.push(pagedList(types, (definition) => {
    const messageArea = element("div");
    const lastOne = types.length === 1 ? "The last type stays: entries need a type." : null;
    const warning = definition.due_dates ? " Its entries will no longer be tracked or reminded." : "";
    return (
      element(
        "article",
        { class: "card" },
        element("h3", null, definition.name),
        element("p", { class: "snippet" }, definition.description),
        element(
          "div",
          { class: "meta" },
          element("span", { class: "path" }, `${definition.folder}/`),
          definition.due_dates ? badge("due dates", "accent") : null,
          definition.schedules ? badge("schedules", "accent") : null,
          definition.extractable ? badge("extractable") : badge("not extracted"),
        ),
        messageArea,
        details("Edit", false, entryTypeForm(definition)),
        element(
          "div",
          { class: "actions" },
          actionButton("Remove type", { action: "remove_entry_type", name: definition.name }, {
            tone: "danger",
            messageArea,
            blockedBecause: lastOne,
            confirm: `Remove type “${definition.name}”? Existing entries keep it; new ones cannot use it.${warning}`,
          }),
        ),
      )
    );
  }));
  parts.push(sectionCard("Add an entry type", null, entryTypeForm(null)));
  return parts;
}

// ---------------------------------------------------------------------------
// Models

function adapterById(overview, id) {
  return overview.catalog.adapters.find((adapter) => adapter.id === id);
}

/** A provider form whose fields follow the chosen adapter's description. */
function providerForm(overview, name, provider) {
  const stored = name ? overview.stored_secrets.includes(`provider:${name}:api_key`) : false;
  const nameInput = textInput(name || "", { required: true, placeholder: "local", pattern: IDENTIFIER_PATTERN, maxlength: 64, readonly: Boolean(name) });
  const adapter = select(
    overview.catalog.adapters.map((descriptor) => [descriptor.id, descriptor.label]),
    provider ? provider.adapter : overview.catalog.adapters[0].id,
  );
  const adapterHint = element("span", { class: "hint" });
  const baseUrl = element("input", { type: "url", value: provider && provider.base_url ? provider.base_url : "" });
  const baseUrlLabel = labelled("Base URL", baseUrl);
  const apiKey = secretInput(stored, "Optional");
  const clearKey = checkbox("Remove the stored key", false);
  const apiKeyField = element("div", { class: "stack" }, labelled("API key", apiKey, "Encrypted with the server's master key; never shown again."), stored ? clearKey.label : null);
  const unlimited = Boolean(provider) && (provider.timeout_seconds === null || provider.timeout_seconds === undefined);
  const timeout = numberInput(provider && !unlimited ? provider.timeout_seconds : 120, { min: 1, max: 86400 });
  const noTimeout = checkbox("Wait as long as the model needs (slow hardware). Connecting still gives up after 30 s.", unlimited);
  const syncTimeout = () => {
    timeout.disabled = noTimeout.input.checked;
  };
  noTimeout.input.addEventListener("change", syncTimeout);
  syncTimeout();
  const retries = numberInput(provider ? provider.max_retries : 2, { min: 0, max: 10 });
  const connection = element(
    "div",
    { class: "stack" },
    element("div", { class: "row" }, labelled("Timeout (s)", timeout, "How long to wait for an answer. A timed-out request is not retried."), labelled("Retries", retries)),
    noTimeout.label,
  );
  const optionsArea = element("div", { class: "stack" });
  let optionBoxes = [];

  const sync = () => {
    const descriptor = adapterById(overview, adapter.value);
    adapterHint.textContent = descriptor.description;
    baseUrlLabel.hidden = descriptor.base_url === "unused";
    baseUrl.required = descriptor.base_url === "required";
    baseUrl.placeholder = descriptor.default_base_url || (descriptor.base_url === "required" ? "http://127.0.0.1:11434/v1" : "");
    apiKeyField.hidden = descriptor.api_key === "unused";
    apiKey.required = descriptor.api_key === "required" && !stored;
    apiKey.placeholder = stored ? "Stored. Type to replace it." : descriptor.api_key === "required" ? "Required" : "Optional";
    connection.hidden = !descriptor.networked;
    optionBoxes = descriptor.options.map((option) => {
      const current =
        provider && provider.adapter === descriptor.id && provider.options && option.key in provider.options
          ? provider.options[option.key]
          : option.default;
      return { key: option.key, ...checkbox(`${option.label} — ${option.description}`, current) };
    });
    optionsArea.replaceChildren(...optionBoxes.map((box) => box.label));
  };
  adapter.addEventListener("change", sync);
  sync();

  return actionForm(
    { class: "stack" },
    () => {
      const descriptor = adapterById(overview, adapter.value);
      const action = { action: "put_model_provider", name: nameInput.value.trim(), adapter: descriptor.id };
      if (descriptor.base_url !== "unused" && baseUrl.value.trim()) {
        action.base_url = baseUrl.value.trim();
      }
      if (descriptor.networked) {
        if (noTimeout.input.checked) {
          action.no_timeout = true;
        } else {
          action.timeout_seconds = optionalNumber(timeout);
        }
        action.max_retries = optionalNumber(retries);
      }
      if (descriptor.api_key !== "unused") {
        action.api_key = secretUpdate(apiKey, stored ? clearKey : null);
      }
      const options = Object.fromEntries(optionBoxes.map((box) => [box.key, box.input.checked]));
      if (Object.keys(options).length) {
        action.options = options;
      }
      return action;
    },
    name ? "Save provider" : "Add provider",
    element("div", { class: "row" }, labelled("Name", nameInput, name ? "Names do not change." : IDENTIFIER_HINT), labelled("Adapter", element("div", { class: "stack" }, adapter, adapterHint))),
    baseUrlLabel,
    apiKeyField,
    connection,
    optionsArea,
  );
}

const OTHER_MODEL = "\u0000other";

/** Model names per provider, asked of the provider once per visit to the tab. */
const providerModelLists = new Map();

function providerModels(name) {
  if (!providerModelLists.has(name)) {
    const listing = api("GET", `/v1/admin/providers/${encodeURIComponent(name)}/models`).then((reply) => reply.models);
    // A failed listing is asked again next time.
    listing.catch(() => providerModelLists.delete(name));
    providerModelLists.set(name, listing);
  }
  return providerModelLists.get(name);
}

/** A task's routes in order, whether stored as a list (chat tasks) or one route (`embed`). */
function taskRoutes(overview, task) {
  const stored = overview.settings.llm.tasks[task];
  if (!stored) {
    return [];
  }
  return Array.isArray(stored) ? stored : [stored];
}

/** One model in a task's list: provider, model and the options its adapter takes. */
function routeEditor(overview, task, capable, route) {
  const isEmbed = task === "embed" || task === "private_embed";
  const provider = select(
    capable.map(([name, config]) => [name, `${name} (${adapterById(overview, config.adapter).label})`]),
    route ? route.provider : capable[0][0],
    { "aria-label": "Provider" },
  );
  const modelSelect = element("select", { "aria-label": "Model" });
  const otherModel = textInput("", { maxlength: 300, placeholder: "Model name as the provider knows it", "aria-label": "Other model" });
  const modelHint = element("span", { class: "hint" });
  const maxTokens = numberInput(route ? route.max_output_tokens : "", { min: 1, placeholder: "default" });
  const maxTokensLabel = labelled("Longest answer (tokens)", maxTokens);
  const effort = select([["", "default"], ...overview.catalog.reasoning_efforts.map((value) => [value, value])], route && route.reasoning_effort ? route.reasoning_effort : "");
  const effortLabel = labelled("Reasoning effort", effort);
  const dimensions = numberInput(route ? route.dimensions : "", { min: 8, placeholder: "default" });
  const dimensionsLabel = labelled("Vector size", dimensions);
  const advanced = details("Advanced", false, element("div", { class: "row" }, maxTokensLabel, effortLabel, dimensionsLabel));

  const syncOther = () => {
    otherModel.hidden = modelSelect.value !== OTHER_MODEL;
    otherModel.required = !otherModel.hidden;
  };
  modelSelect.addEventListener("change", syncOther);

  // Fills the model list from the provider; the routed model stays chosen
  // even when the provider no longer lists it.
  let asked = 0;
  const fillModels = async (name) => {
    const ticket = ++asked;
    const current = route && route.provider === name ? route.model : "";
    const offer = (models, hintText) => {
      if (ticket !== asked) {
        return;
      }
      const choices = models.map((model) => [model, model]);
      if (current && !models.includes(current)) {
        choices.unshift([current, `${current} (current; not listed)`]);
      }
      choices.push([OTHER_MODEL, "Other…"]);
      modelSelect.replaceChildren(...choices.map(([value, text]) => element("option", { value }, text)));
      modelSelect.value = current || (models.length ? models[0] : OTHER_MODEL);
      modelSelect.disabled = false;
      modelHint.textContent = hintText;
      syncOther();
    };
    modelSelect.replaceChildren(element("option", { value: "" }, "Asking the provider…"));
    modelSelect.disabled = true;
    otherModel.hidden = true;
    modelHint.textContent = "";
    try {
      const listed = await providerModels(name);
      // Embedding models first for the embed task; providers list both kinds.
      const models = isEmbed ? [...listed].sort((a, b) => Number(/embed/i.test(b)) - Number(/embed/i.test(a))) : listed;
      offer(models, models.length ? `${name} offers ${models.length} model${models.length === 1 ? "" : "s"}.` : `${name} listed no models; type one under Other.`);
    } catch (error) {
      offer([], `Could not ask ${name} for its models (${error.message}); type one under Other.`);
    }
  };
  const sync = () => {
    const descriptor = adapterById(overview, overview.settings.llm.providers[provider.value].adapter);
    fillModels(provider.value);
    maxTokensLabel.hidden = isEmbed || !descriptor.max_output_tokens;
    effortLabel.hidden = isEmbed || !descriptor.reasoning_effort;
    dimensionsLabel.hidden = !isEmbed || !descriptor.dimensions;
    advanced.hidden = maxTokensLabel.hidden && effortLabel.hidden && dimensionsLabel.hidden;
  };
  provider.addEventListener("change", sync);
  sync();

  const position = element("span", { class: "route-position" });
  const buttons = element("div", { class: "actions" });
  const container = element(
    "li",
    { class: "route-item" },
    element("div", { class: "row" }, element("div", null, position, labelled("Provider", provider)), labelled("Model", element("div", { class: "stack" }, modelSelect, otherModel, modelHint))),
    advanced,
    buttons,
  );
  return {
    container,
    buttons,
    position,
    spec: () => {
      const spec = { provider: provider.value, model: modelSelect.value === OTHER_MODEL ? otherModel.value.trim() : modelSelect.value };
      if (!maxTokensLabel.hidden && maxTokens.value) {
        spec.max_output_tokens = Number(maxTokens.value);
      }
      if (!effortLabel.hidden && effort.value) {
        spec.reasoning_effort = effort.value;
      }
      if (!dimensionsLabel.hidden && dimensions.value) {
        spec.dimensions = Number(dimensions.value);
      }
      return spec;
    },
  };
}

/** A task's models in order, only from providers that can serve it. Chat
 *  routes take fallbacks; embedding routes take one model. */
function routeRow(overview, task) {
  const routes = taskRoutes(overview, task);
  const isEmbed = task === "embed" || task === "private_embed";
  const capable = Object.entries(overview.settings.llm.providers).filter(([, provider]) => {
    const descriptor = adapterById(overview, provider.adapter);
    return descriptor && (isEmbed ? descriptor.serves_embeddings : descriptor.serves_chat);
  });
  const routed = routes.map((route) => `${route.provider} · ${route.model}`);
  const heading = element(
    "h3",
    null,
    task,
    " ",
    routed.length ? badge(routed[0], "accent") : badge("not routed"),
    routed.length > 1 ? badge(`+${routed.length - 1} fallback${routed.length > 2 ? "s" : ""}`) : null,
  );
  const hint = element("p", { class: "hint" }, TASK_HINTS[task] || "");
  if (!capable.length) {
    return element("article", { class: "card" }, heading, hint, element("p", { class: "hint" }, `No provider can serve this task yet; add one that ${isEmbed ? "makes embeddings" : "serves chat"}.`));
  }

  const list = element("ol", { class: "route-list" });
  const editors = [];
  const addButton = element("button", { type: "button", class: "small" });
  const render = () => {
    list.replaceChildren(...editors.map((editor) => editor.container));
    editors.forEach((editor, index) => {
      editor.position.textContent = isEmbed ? "" : index === 0 ? "First choice" : `Fallback ${index}`;
      const move = (offset) => {
        const [moved] = editors.splice(index, 1);
        editors.splice(index + offset, 0, moved);
        render();
      };
      editor.buttons.replaceChildren(
        ...[
        isEmbed ? null : element("button", { type: "button", class: "small", disabled: index === 0, title: "Try earlier", onclick: () => move(-1) }, "↑"),
        isEmbed ? null : element("button", { type: "button", class: "small", disabled: index === editors.length - 1, title: "Try later", onclick: () => move(1) }, "↓"),
        element(
          "button",
          {
            type: "button",
            class: "small danger",
            onclick: () => {
              editors.splice(index, 1);
              render();
            },
          },
          "Remove",
        ),
        ].filter(Boolean),
      );
    });
    addButton.textContent = editors.length ? "Add a fallback model" : "Choose a model";
    // `embed` holds one model: vectors from different models cannot be compared.
    addButton.hidden = isEmbed && editors.length >= 1;
  };
  addButton.addEventListener("click", () => {
    editors.push(routeEditor(overview, task, capable, null));
    render();
  });
  for (const route of routes) {
    if (overview.settings.llm.providers[route.provider]) {
      editors.push(routeEditor(overview, task, capable, route));
    }
  }
  render();

  return element(
    "article",
    { class: "card" },
    heading,
    hint,
    element(
      "p",
      { class: "hint" },
      isEmbed
        ? "One model: vectors from different models cannot be compared, so there is no fallback."
        : "Models are tried in order: when one fails (down, an error, a refusal, an answer cut short), the next one answers. No models leaves the task unavailable.",
    ),
    actionForm(
      { class: "stack" },
      () => ({ action: "route_task", task, routes: editors.map((editor) => editor.spec()) }),
      "Save",
      list,
      element("div", { class: "actions" }, addButton),
    ),
  );
}

function modelsTab(overview) {
  // Providers may have changed since the last visit: ask them again.
  providerModelLists.clear();
  const parts = [];
  const providers = Object.entries(overview.settings.llm.providers);
  parts.push(element("h3", null, "Providers"));
  if (!providers.length) {
    parts.push(notice("info", "No providers. Add a local server (such as Ollama) or a hosted API: an embedding model makes search understand meaning, a chat model extracts entries."));
  }
  parts.push(pagedList(providers, ([name, provider]) => {
    const messageArea = element("div");
    const descriptor = adapterById(overview, provider.adapter);
    const hasKey = overview.stored_secrets.includes(`provider:${name}:api_key`);
    const routedTasks = overview.catalog.tasks.filter((task) => taskRoutes(overview, task).some((route) => route.provider === name));
    return (
      element(
        "article",
        { class: "card" },
        element("h3", null, name),
        element(
          "div",
          { class: "meta" },
          badge(descriptor ? descriptor.label : provider.adapter, "accent"),
          provider.base_url ? element("span", { class: "path" }, provider.base_url) : null,
          hasKey ? badge("API key stored", "success") : null,
          routedTasks.length ? element("span", null, `serves ${routedTasks.join(", ")}`) : null,
        ),
        messageArea,
        details("Edit", false, providerForm(overview, name, provider)),
        element(
          "div",
          { class: "actions" },
          actionButton("Remove", { action: "remove_model_provider", name }, {
            tone: "danger",
            messageArea,
            blockedBecause: routedTasks.length ? `serves ${routedTasks.join(", ")}; route them elsewhere first` : null,
            confirm: `Remove provider “${name}” and its stored key?`,
          }),
        ),
      )
    );
  }));
  parts.push(sectionCard("Add a provider", null, providerForm(overview, null, null)));
  parts.push(element("h3", null, "Tasks"), element("p", { class: "hint" }, "Each kind of work goes to the models you list for it, in order. A task with no model is unavailable."));
  for (const task of overview.catalog.tasks) {
    parts.push(routeRow(overview, task));
  }
  return parts;
}

// ---------------------------------------------------------------------------
// Reminders

function channelForm(overview, channel) {
  const name = channel ? channel.name : null;
  const stored = name ? overview.stored_secrets.includes(`channel:${name}:bearer_token`) : false;
  const nameInput = textInput(name || "", { required: true, placeholder: "phone", pattern: IDENTIFIER_PATTERN, maxlength: 64, readonly: Boolean(name) });
  const kind = select(overview.catalog.channel_kinds.map((value) => [value, value === "log" ? "log (server journal)" : "webhook (HTTP POST)"]), channel ? channel.kind : "webhook");
  const url = element("input", { type: "url", value: channel && channel.url ? channel.url : "", placeholder: "https://hooks.example.org/reminders" });
  const token = secretInput(stored, "Optional bearer token");
  const clearToken = checkbox("Remove the stored token", false);
  const timeout = numberInput(channel ? channel.timeout_seconds : 10, { min: 1, max: 600 });
  const webhookFields = element(
    "div",
    { class: "stack" },
    labelled("URL", url),
    labelled("Bearer token", token, "Sent as Authorization: Bearer …; encrypted at rest."),
    stored ? clearToken.label : null,
    labelled("Timeout (s)", timeout),
  );
  // A webhook needs its URL; a log channel takes nothing.
  const sync = () => {
    webhookFields.hidden = kind.value !== "webhook";
    url.required = kind.value === "webhook";
  };
  kind.addEventListener("change", sync);
  sync();
  return actionForm(
    { class: "stack" },
    () =>
      kind.value === "webhook"
        ? {
            action: "put_channel",
            name: nameInput.value.trim(),
            kind: "webhook",
            url: url.value.trim(),
            timeout_seconds: optionalNumber(timeout),
            bearer_token: secretUpdate(token, stored ? clearToken : null),
          }
        : { action: "put_channel", name: nameInput.value.trim(), kind: "log" },
    name ? "Save channel" : "Add channel",
    element("div", { class: "row" }, labelled("Name", nameInput, "Users pick channels by this name."), labelled("Kind", kind)),
    webhookFields,
  );
}

function remindersAdminTab(overview) {
  const reminders = overview.settings.reminders;
  const tick = numberInput(reminders.tick_seconds, { min: 1, max: 86400, required: true });
  const attempts = numberInput(reminders.max_attempts, { min: 1, max: 100, required: true });
  const age = numberInput(reminders.max_delivery_age_hours, { min: 1, max: 8760, required: true });
  const parts = [
    sectionCard(
      "Schedule",
      "Reminders are sent on time: the scheduler wakes when the next one is due (a set reminder, a routine's schedule, or someone's delivery time for commitment reminders). The tick is the longest it waits in between, and when failed deliveries are retried.",
      actionForm(
        { class: "stack" },
        () => ({
          action: "set_reminder_schedule",
          tick_seconds: Number(tick.value),
          max_attempts: Number(attempts.value),
          max_delivery_age_hours: Number(age.value),
        }),
        "Save schedule",
        element("div", { class: "row" }, labelled("Tick every (s)", tick, "Longest wait between checks; failed deliveries are retried then."), labelled("Delivery attempts", attempts, "Tries per reminder and channel before it counts as failed."), labelled("Give up after (hours)", age, "Older reminders are not pushed, only listed; also how far back a restart catches up.")),
      ),
    ),
    element("h3", null, "Channels"),
  ];
  if (!reminders.channels.length) {
    parts.push(notice("info", "No channels: reminders are only listed in the web UI. Add “log” to see them in the server journal, or a webhook."));
  }
  parts.push(pagedList(reminders.channels, (channel) => {
    const messageArea = element("div");
    return (
      element(
        "article",
        { class: "card" },
        element("h3", null, channel.name),
        element(
          "div",
          { class: "meta" },
          badge(channel.kind, "accent"),
          channel.url ? element("span", { class: "path" }, channel.url) : null,
          overview.stored_secrets.includes(`channel:${channel.name}:bearer_token`) ? badge("token stored", "success") : null,
        ),
        messageArea,
        details("Edit", false, channelForm(overview, channel)),
        element(
          "div",
          { class: "actions" },
          actionButton("Remove", { action: "remove_channel", name: channel.name }, {
            tone: "danger",
            messageArea,
            confirm: `Remove channel “${channel.name}”? Reminders to it are abandoned.`,
          }),
        ),
      )
    );
  }));
  parts.push(sectionCard("Add a channel", null, channelForm(overview, null)));
  return parts;
}

// ---------------------------------------------------------------------------
// General: git identity and ingestion thresholds

function generalTab(overview) {
  const settings = overview.settings;
  const committerName = textInput(settings.committer_name, { required: true, maxlength: 300 });
  const committerEmail = element("input", { type: "email", value: settings.committer_email, required: true });
  const ingest = settings.ingest;
  // [label, minimum, maximum, step]: fractions are 0 to 1, counts at least 1.
  const fields = {
    max_part_chars: ["Characters per model call", 1, 1000000, 1],
    max_parts: ["Most calls per source", 1, 10000, 1],
    max_source_bytes: ["Largest source (bytes)", 1, 100000000, 1],
    duplicate_similarity: ["Duplicate at similarity ≥", 0, 1, 0.01],
    related_similarity: ["Send to the conflict judge at similarity ≥", 0, 1, 0.01],
    max_neighbors: ["Entries offered to the judge", 0, 100, 1],
    min_confidence: ["Drop extracted items below confidence", 0, 1, 0.01],
  };
  const inputs = Object.fromEntries(
    Object.entries(fields).map(([key, [, min, max, step]]) => [key, numberInput(ingest[key], { min, max, step, required: true })]),
  );
  return [
    sectionCard(
      "Git identity",
      "Author of the commits the service makes in space repositories. The person who made a change is in each commit message.",
      actionForm(
        { class: "stack" },
        () => ({ action: "set_committer", name: committerName.value.trim(), email: committerEmail.value.trim() }),
        "Save",
        element("div", { class: "row" }, labelled("Name", committerName), labelled("Email", committerEmail)),
      ),
    ),
    sectionCard(
      "Ingestion",
      "How sources are split for the model and how proposals are deduplicated.",
      actionForm(
        { class: "stack" },
        () => ({
          action: "set_ingest_settings",
          settings: Object.fromEntries(Object.entries(inputs).map(([key, input]) => [key, Number(input.value)])),
        }),
        "Save",
        element("div", { class: "row" }, Object.entries(fields).map(([key, [label]]) => labelled(label, inputs[key]))),
      ),
    ),
  ];
}

// ---------------------------------------------------------------------------
// History and audit

async function historyTab(route, overview) {
  const deniedOnly = route.query.has("denied");
  const spaceFilter = route.query.get("space") || "";
  const auditQuery = new URLSearchParams({ limit: String(PAGE_SIZE), offset: String(offsetFrom(route, "audit_offset")) });
  if (deniedOnly) {
    auditQuery.set("outcome", "denied");
  }
  if (spaceFilter) {
    auditQuery.set("space", spaceFilter);
  }
  const [history, audit] = await Promise.all([
    api("GET", `/v1/admin/history?limit=${PAGE_SIZE}&offset=${offsetFrom(route, "history_offset")}`),
    api("GET", `/v1/admin/audit?${auditQuery}`),
  ]);
  const denied = checkbox("Denied only", deniedOnly);
  const space = select(
    [["", "All spaces"], ...overview.settings.spaces.map((candidate) => [candidate.id, candidate.id])],
    spaceFilter,
    { "aria-label": "Space" },
  );
  const applyFilters = () => navigate(routeHref("admin/history", { denied: denied.input.checked, space: space.value }));
  denied.input.addEventListener("change", applyFilters);
  space.addEventListener("change", applyFilters);
  return [
    element("h3", null, "Configuration changes"),
    element(
      "ol",
      { class: "history" },
      history.revisions.map((revision) =>
        element(
          "li",
          null,
          element("strong", null, `#${revision.revision} `),
          revision.summary,
          element("div", { class: "meta" }, element("span", null, formatTimestamp(revision.created_at)), element("span", null, `by ${revision.created_by}`)),
        ),
      ),
    ),
    pager(history.page, history.revisions.length, "history_offset"),
    element("div", { class: "view-header" }, element("h3", null, "Audit log"), element("div", { class: "filters" }, space, denied.label)),
    audit.events.length
      ? element(
          "div",
          { class: "table-scroll" },
          element(
            "table",
            { class: "audit" },
            element("thead", null, element("tr", null, ["When", "Who", "Operation", "Space", "Target", "Outcome"].map((heading) => element("th", null, heading)))),
            element(
              "tbody",
              null,
              audit.events.map((event) =>
                element(
                  "tr",
                  { class: event.outcome === "denied" ? "denied" : null },
                  element("td", null, formatTimestamp(event.occurred_at)),
                  element("td", null, event.principal_id || "—"),
                  element("td", null, event.operation),
                  element("td", null, event.space_id || "—"),
                  element("td", { class: "path" }, event.target_path || ""),
                  element("td", null, event.outcome, event.reason ? element("div", { class: "hint" }, event.reason) : null),
                ),
              ),
            ),
          ),
        )
      : emptyState("Nothing logged."),
    pager(audit.page, audit.events.length, "audit_offset"),
  ];
}

// ---------------------------------------------------------------------------
// The view

async function adminView(route) {
  const tab = ADMIN_TABS.some(([name]) => name === route.segments[0]) ? route.segments[0] : "spaces";
  if (tab !== "tokens") {
    adminState.issuedToken = null;
  }
  const tabs = element(
    "nav",
    { class: "tabs", "aria-label": "Administration" },
    ADMIN_TABS.map(([name, text]) => element("a", { href: `#/admin/${name}`, "aria-current": name === tab ? "page" : null }, text)),
  );
  const overview = await api("GET", "/v1/admin");
  const builders = {
    spaces: spacesTab,
    people: peopleTab,
    roles: rolesTab,
    tokens: tokensTab,
    types: typesTab,
    models: modelsTab,
    reminders: remindersAdminTab,
    general: generalTab,
  };
  const body = tab === "history" ? await historyTab(route, overview) : builders[tab](overview);
  return element(
    "div",
    { class: "admin" },
    viewHeader("Administration", `Changes apply at once and are kept as configuration revisions (now #${overview.revision.revision}).`),
    overview.problems.length
      ? notice("error", "The server could not use part of its configuration at startup:", element("ul", null, overview.problems.map((problem) => element("li", null, problem))))
      : null,
    tabs,
    body,
  );
}

VIEWS.admin = adminView;
