// Memory web UI: the administration section, for admins only. Every change
// goes through `POST api/v1/admin/actions` and takes effect at once on the
// server. Builds on the helpers in app.js; like it, adds all text through
// `element()` and never through `innerHTML`.
"use strict";

const ADMIN_TABS = [
  ["spaces", "Spaces"],
  ["people", "People"],
  ["tokens", "Tokens"],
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
  manage_notifications: "own reminder settings",
  administer: "administer the server",
};

const TOKEN_PRESETS = {
  user: ["search", "read", "list_commitments", "write_inbox", "review_inbox", "update_commitment", "manage_notifications"],
  agent: ["search", "read", "list_commitments", "write_inbox"],
  reader: ["search", "read", "list_commitments", "manage_notifications"],
};

const TASK_HINTS = {
  extract: "Turns ingested text into proposed entries.",
  embed: "Vectors for semantic search and duplicate detection. Changing it re-indexes every space.",
  summarize: "Digests and index pages.",
  sensitive: "Extraction for spaces marked sensitive; never falls back to another route. Use a local model.",
  conflict_check: "Decides whether a proposal duplicates, refines or contradicts existing entries.",
};

const ROLE_HINTS = {
  owner: "everything in the space",
  editor: "read, write, review, complete",
  reader: "read only",
  "agent-only": "read and propose, never review",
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
  // Spaces and permissions may have changed for the signed-in admin too.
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
  return form;
}

/** A small button that sends one action, optionally after a confirmation. */
function actionButton(text, action, options) {
  const settings = options || {};
  const button = element("button", { type: "button", class: settings.tone ? `small ${settings.tone}` : "small" }, text);
  button.addEventListener("click", () => {
    if (settings.confirm && !confirm(settings.confirm)) {
      return;
    }
    busy(button, settings.messageArea, () => administer(action));
  });
  return button;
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

function principalOptions(overview, includeNone) {
  const options = overview.principals.map((principal) => [
    principal.principal_id,
    `${principal.display_name} (${principal.principal_id})`,
  ]);
  return includeNone ? [["", "—"], ...options] : options;
}

function roleSelect(overview, selected) {
  return select(
    overview.catalog.roles.map((role) => [role, `${role} — ${ROLE_HINTS[role] || ""}`]),
    selected || "editor",
  );
}

function fieldset(legend, ...children) {
  return element("fieldset", null, element("legend", null, legend), ...children);
}

function sectionCard(title, lede, ...children) {
  return element(
    "section",
    { class: "card stack" },
    element("h3", null, title),
    lede ? element("p", { class: "hint" }, lede) : null,
    ...children,
  );
}

function details(summary, open, ...children) {
  return element("details", { class: "editor", open }, element("summary", null, summary), element("div", { class: "stack" }, ...children));
}

// ---------------------------------------------------------------------------
// Spaces

function spacesTab(overview) {
  const parts = [];
  if (!overview.settings.spaces.length) {
    parts.push(notice("info", "No spaces yet. Add one below; each space is its own git repository."));
  }
  for (const space of overview.settings.spaces) {
    const messageArea = element("div");
    const members = overview.memberships.filter((membership) => membership.space_id === space.id);
    const memberRows = members.map((membership) => {
      const principal = overview.principals.find((candidate) => candidate.principal_id === membership.principal_id);
      const roles = roleSelect(overview, membership.role);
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
        }),
      );
    });

    const newMember = select(principalOptions(overview, false).filter(([id]) => !members.some((member) => member.principal_id === id)), "");
    const newRole = roleSelect(overview, "editor");
    const addMember = actionForm(
      { class: "row-inline" },
      () => ({ action: "set_membership", space_id: space.id, principal_id: newMember.value, role: newRole.value }),
      "Add member",
      newMember,
      newRole,
    );

    const sensitive = checkbox("Sensitive: extraction uses only the `sensitive` model route", space.sensitive);
    const ownerNames = textInput(space.owner_names.join(", "), { placeholder: "Names the owner goes by in sources" });
    const editForm = actionForm(
      { class: "stack" },
      () => ({
        action: "put_space",
        space_id: space.id,
        sensitive: sensitive.input.checked,
        owner_names: splitList(ownerNames.value),
      }),
      "Save",
      sensitive.label,
      labelled("Owner names", ownerNames, "Used to tell the owner's statements from other people's."),
    );

    parts.push(
      element(
        "article",
        { class: "card" },
        element("h3", null, space.id),
        element(
          "div",
          { class: "meta" },
          element("span", { class: "path" }, space.path),
          space.sensitive ? badge("sensitive", "warning") : null,
          badge(`${members.length} member${members.length === 1 ? "" : "s"}`),
        ),
        members.length ? element("ul", { class: "plain" }, memberRows) : element("p", { class: "hint" }, "No members: nobody can read this space."),
        newMember.options.length ? addMember : null,
        messageArea,
        details("Settings", false, editForm),
        element(
          "div",
          { class: "actions" },
          actionButton("Remove space", { action: "remove_space", space_id: space.id }, {
            tone: "danger",
            messageArea,
            confirm: `Remove “${space.id}”? Its memberships end; the repository stays at ${space.path}.`,
          }),
        ),
      ),
    );
  }

  const spaceId = textInput("", { required: true, placeholder: "family", pattern: "[a-z0-9][a-z0-9\\-]*" });
  const path = textInput("", { class: "path", placeholder: `${overview.spaces_dir}/<id>` });
  const sensitive = checkbox("Sensitive", false);
  const ownerNames = textInput("", { placeholder: "Comma-separated" });
  const owner = select(principalOptions(overview, false), state.session.principal.principal_id);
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
          sensitive: sensitive.input.checked,
          owner_names: splitList(ownerNames.value),
          owner: owner.value,
        }),
        "Add space",
        element("div", { class: "row" }, labelled("Id", spaceId, "Lowercase letters, digits and dashes."), labelled("Owner", owner)),
        labelled("Repository path", path, "Absolute; leave empty for the default."),
        labelled("Owner names", ownerNames),
        sensitive.label,
      ),
    ),
  );
  return parts;
}

// ---------------------------------------------------------------------------
// People

function peopleTab(overview) {
  const parts = [];
  for (const principal of overview.principals) {
    const messageArea = element("div");
    const memberships = overview.memberships.filter((membership) => membership.principal_id === principal.principal_id);
    const tokens = overview.tokens.filter((token) => token.principal_id === principal.principal_id && !token.revoked_at);
    const displayName = textInput(principal.display_name, { required: true });
    const kind = select([["user", "User"], ["agent", "Agent"]], principal.kind);
    const admin = checkbox("Admin: may change configuration and access", principal.admin);
    const isMe = principal.principal_id === state.session.principal.principal_id;
    parts.push(
      element(
        "article",
        { class: "card" },
        element("h3", null, principal.display_name, " ", element("span", { class: "path" }, principal.principal_id)),
        element(
          "div",
          { class: "meta" },
          badge(principal.kind, principal.kind === "agent" ? "" : "accent"),
          principal.admin ? badge("admin", "warning") : null,
          isMe ? badge("you", "success") : null,
          element("span", null, memberships.length ? memberships.map((membership) => `${membership.space_id} (${membership.role})`).join(", ") : "no spaces"),
          element("span", null, `${tokens.length} active token${tokens.length === 1 ? "" : "s"}`),
        ),
        messageArea,
        details(
          "Edit",
          false,
          actionForm(
            { class: "stack" },
            () => ({
              action: "put_principal",
              principal_id: principal.principal_id,
              display_name: displayName.value.trim(),
              kind: kind.value,
              admin: admin.input.checked,
            }),
            "Save",
            element("div", { class: "row" }, labelled("Display name", displayName), labelled("Kind", kind)),
            admin.label,
          ),
        ),
        isMe
          ? null
          : element(
              "div",
              { class: "actions" },
              actionButton("Remove", { action: "remove_principal", principal_id: principal.principal_id }, {
                tone: "danger",
                messageArea,
                confirm: `Remove ${principal.display_name}? Their memberships end and their tokens are revoked.`,
              }),
            ),
      ),
    );
  }

  const principalId = textInput("", { required: true, placeholder: "alice" });
  const displayName = textInput("", { required: true, placeholder: "Alice" });
  const kind = select([["user", "User (a person)"], ["agent", "Agent (an AI client)"]], "user");
  const admin = checkbox("Admin", false);
  parts.push(
    sectionCard(
      "Add a person or agent",
      "Then give them a role in a space (Spaces) and a token (Tokens).",
      actionForm(
        { class: "stack" },
        () => ({
          action: "put_principal",
          principal_id: principalId.value.trim(),
          display_name: displayName.value.trim(),
          kind: kind.value,
          admin: admin.input.checked,
        }),
        "Add",
        element("div", { class: "row" }, labelled("Id", principalId, "Lowercase; used in git history and the audit log."), labelled("Display name", displayName), labelled("Kind", kind)),
        admin.label,
      ),
    ),
  );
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
        element("span", null, token.all_spaces ? "all spaces" : token.allowed_spaces.join(", ") || "no spaces"),
        element("span", null, `created ${formatTimestamp(token.created_at)}`),
      ),
      token.description ? element("p", { class: "snippet" }, token.description) : null,
      element("div", { class: "meta" }, token.allowed_operations.map((operation) => badge(operation, operation === "administer" ? "warning" : ""))),
      messageArea,
      token.revoked_at || isCurrent
        ? null
        : element(
            "div",
            { class: "actions" },
            actionButton("Revoke", { action: "revoke_token", token_id: token.token_id }, {
              tone: "danger",
              messageArea,
              confirm: `Revoke token “${token.token_id}”? Anything using it stops working.`,
            }),
          ),
    );
  };
  parts.push(...active.map(tokenCard));

  const principal = select(principalOptions(overview, false), "");
  const tokenId = textInput("", { placeholder: "Generated if empty" });
  const description = textInput("", { placeholder: "Laptop CLI, Claude Code MCP, …" });
  const allSpaces = checkbox("All spaces this principal is a member of, including future ones", true);
  const spaceBoxes = overview.settings.spaces.map((space) => ({ spaceId: space.id, ...checkbox(space.id, false) }));
  const spacePicker = element("div", { class: "choices" }, spaceBoxes.map((box) => box.label));
  const syncSpaces = () => {
    spacePicker.hidden = allSpaces.input.checked;
  };
  allSpaces.input.addEventListener("change", syncSpaces);
  syncSpaces();
  const operationBoxes = overview.catalog.operations.map((operation) => ({
    operation,
    ...checkbox(`${operation} — ${OPERATION_HINTS[operation] || ""}`, TOKEN_PRESETS.user.includes(operation)),
  }));
  const applyPreset = (name) => {
    for (const box of operationBoxes) {
      box.input.checked = name === "admin" || TOKEN_PRESETS[name].includes(box.operation);
    }
  };
  principal.addEventListener("change", () => {
    const chosen = overview.principals.find((candidate) => candidate.principal_id === principal.value);
    applyPreset(chosen && chosen.kind === "agent" ? "agent" : "user");
  });
  const presetButtons = [
    ["user", "Person"],
    ["agent", "AI agent"],
    ["reader", "Read only"],
    ["admin", "Everything"],
  ].map(([name, text]) => {
    const button = element("button", { type: "button", class: "small" }, text);
    button.addEventListener("click", () => applyPreset(name));
    return button;
  });

  parts.push(
    sectionCard(
      "Issue a token",
      "A token signs in the web UI, the CLI (MEMORY_TOKEN) or an MCP client. What it may do is the overlap of its operations and the holder's role in each space.",
      actionForm(
        { class: "stack" },
        () => {
          const operations = operationBoxes.filter((box) => box.input.checked).map((box) => box.operation);
          const spaces = spaceBoxes.filter((box) => box.input.checked).map((box) => box.spaceId);
          return {
            action: "issue_token",
            principal_id: principal.value,
            token_id: tokenId.value.trim() || null,
            description: description.value.trim() || null,
            all_spaces: allSpaces.input.checked,
            spaces: allSpaces.input.checked ? [] : spaces,
            operations,
          };
        },
        "Issue token",
        element("div", { class: "row" }, labelled("For", principal), labelled("Token id", tokenId), labelled("Description", description)),
        fieldset("Spaces", allSpaces.label, spacePicker),
        fieldset("Operations", element("div", { class: "actions" }, presetButtons), element("div", { class: "stack" }, operationBoxes.map((box) => box.label))),
      ),
    ),
  );
  if (revoked.length) {
    parts.push(details(`Revoked tokens (${revoked.length})`, false, revoked.map(tokenCard)));
  }
  return parts;
}

// ---------------------------------------------------------------------------
// Models

function providerForm(overview, name, provider) {
  const stored = name ? overview.stored_secrets.includes(`provider:${name}:api_key`) : false;
  const nameInput = textInput(name || "", { required: true, placeholder: "anthropic", readonly: name ? true : null });
  const kind = select(
    overview.catalog.provider_kinds.map((value) => [value, value]),
    provider ? provider.kind : "anthropic",
  );
  const baseUrl = textInput(provider ? provider.base_url : "", { placeholder: "Default for the kind; for Ollama http://127.0.0.1:11434/v1" });
  const apiKey = secretInput(stored, "Not needed for local servers");
  const clearKey = checkbox("Remove the stored key", false);
  const timeout = numberInput(provider ? provider.timeout_seconds : 120, { min: 1 });
  const retries = numberInput(provider ? provider.max_retries : 2, { min: 0, max: 10 });
  const fallbacks = checkbox("Server-side fallback when Claude declines (Anthropic)", provider ? provider.server_fallbacks : true);
  return actionForm(
    { class: "stack" },
    () => ({
      action: "put_model_provider",
      name: nameInput.value.trim(),
      kind: kind.value,
      base_url: baseUrl.value.trim() || null,
      timeout_seconds: optionalNumber(timeout),
      max_retries: optionalNumber(retries),
      server_fallbacks: fallbacks.input.checked,
      api_key: secretUpdate(apiKey, stored ? clearKey : null),
    }),
    name ? "Save provider" : "Add provider",
    element("div", { class: "row" }, labelled("Name", nameInput), labelled("Kind", kind)),
    labelled("Base URL", baseUrl),
    labelled("API key", apiKey, "Encrypted with the server's master key; never shown again."),
    stored ? clearKey.label : null,
    element("div", { class: "row" }, labelled("Timeout (s)", timeout), labelled("Retries", retries)),
    fallbacks.label,
  );
}

function routeRow(overview, task) {
  const route = overview.settings.llm.tasks[task];
  const providers = Object.keys(overview.settings.llm.providers);
  const provider = select([["", "— not routed —"], ...providers.map((name) => [name, name])], route ? route.provider : "");
  const model = textInput(route ? route.model : "", { placeholder: task === "embed" ? "nomic-embed-text, hashing, …" : "claude-opus-5-5, llama3.1, …" });
  const maxTokens = numberInput(route ? route.max_tokens : "", { min: 1, placeholder: "default" });
  const effort = select([["", "default"], ["low", "low"], ["medium", "medium"], ["high", "high"], ["max", "max"]], route && route.effort ? route.effort : "");
  const dimensions = numberInput(route ? route.dimensions : "", { min: 8, placeholder: "default" });
  return element(
    "article",
    { class: "card" },
    element("h3", null, task, " ", route ? badge(`${route.provider} · ${route.model}`, "accent") : badge("not routed")),
    element("p", { class: "hint" }, TASK_HINTS[task] || ""),
    actionForm(
      { class: "stack" },
      () => {
        if (!provider.value) {
          return { action: "route_task", task, route: null };
        }
        if (!model.value.trim()) {
          throw new Error("Name the model for this route.");
        }
        return {
          action: "route_task",
          task,
          route: {
            provider: provider.value,
            model: model.value.trim(),
            max_tokens: optionalNumber(maxTokens),
            effort: effort.value || null,
            dimensions: optionalNumber(dimensions),
          },
        };
      },
      "Save route",
      element("div", { class: "row" }, labelled("Provider", provider), labelled("Model", model)),
      details(
        "Advanced",
        false,
        element(
          "div",
          { class: "row" },
          labelled("Max output tokens", maxTokens),
          labelled("Effort (Anthropic)", effort),
          task === "embed" ? labelled("Dimensions (hashing)", dimensions) : null,
        ),
      ),
    ),
  );
}

function modelsTab(overview) {
  const parts = [];
  const providers = Object.entries(overview.settings.llm.providers);
  parts.push(element("h3", null, "Providers"));
  if (!providers.length) {
    parts.push(
      notice(
        "info",
        "No providers. Add “hashing” (offline, no model) for basic semantic search, a local OpenAI-compatible server such as Ollama, or Anthropic for extraction.",
      ),
    );
  }
  for (const [name, provider] of providers) {
    const messageArea = element("div");
    const hasKey = overview.stored_secrets.includes(`provider:${name}:api_key`);
    parts.push(
      element(
        "article",
        { class: "card" },
        element("h3", null, name),
        element(
          "div",
          { class: "meta" },
          badge(provider.kind, "accent"),
          provider.base_url ? element("span", { class: "path" }, provider.base_url) : null,
          hasKey ? badge("API key stored", "success") : provider.api_key_env ? badge(`key from $${provider.api_key_env}`) : null,
        ),
        messageArea,
        details("Edit", false, providerForm(overview, name, provider)),
        element(
          "div",
          { class: "actions" },
          actionButton("Remove", { action: "remove_model_provider", name }, {
            tone: "danger",
            messageArea,
            confirm: `Remove provider “${name}” and its stored key?`,
          }),
        ),
      ),
    );
  }
  parts.push(sectionCard("Add a provider", null, providerForm(overview, null, null)));
  parts.push(element("h3", null, "Tasks"), element("p", { class: "hint" }, "Each kind of work goes to one provider and model. A task with no route is unavailable."));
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
  const nameInput = textInput(name || "", { required: true, placeholder: "phone", readonly: name ? true : null });
  const kind = select(overview.catalog.channel_kinds.map((value) => [value, value === "log" ? "log (server journal)" : "webhook (HTTP POST)"]), channel ? channel.kind : "webhook");
  const url = textInput(channel ? channel.url : "", { placeholder: "https://ntfy.sh/your-topic" });
  const token = secretInput(stored, "Optional bearer token");
  const clearToken = checkbox("Remove the stored token", false);
  const timeout = numberInput(channel ? channel.timeout_seconds : 10, { min: 1 });
  const webhookFields = element(
    "div",
    { class: "stack" },
    labelled("URL", url),
    labelled("Bearer token", token, "Sent as Authorization: Bearer …; encrypted at rest."),
    stored ? clearToken.label : null,
    labelled("Timeout (s)", timeout),
  );
  const sync = () => {
    webhookFields.hidden = kind.value !== "webhook";
  };
  kind.addEventListener("change", sync);
  sync();
  return actionForm(
    { class: "stack" },
    () => ({
      action: "put_channel",
      name: nameInput.value.trim(),
      kind: kind.value,
      url: kind.value === "webhook" ? url.value.trim() || null : null,
      timeout_seconds: optionalNumber(timeout),
      bearer_token: kind.value === "webhook" ? secretUpdate(token, stored ? clearToken : null) : undefined,
    }),
    name ? "Save channel" : "Add channel",
    element("div", { class: "row" }, labelled("Name", nameInput, "Users pick channels by this name."), labelled("Kind", kind)),
    webhookFields,
  );
}

function remindersAdminTab(overview) {
  const reminders = overview.settings.reminders;
  const tick = numberInput(reminders.tick_seconds, { min: 1, required: true });
  const attempts = numberInput(reminders.max_attempts, { min: 1, required: true });
  const age = numberInput(reminders.max_delivery_age_hours, { min: 1, required: true });
  const parts = [
    sectionCard(
      "Schedule",
      "The scheduler plans reminders and retries failed deliveries on every tick.",
      actionForm(
        { class: "stack" },
        () => ({
          action: "set_reminder_schedule",
          tick_seconds: Number(tick.value),
          max_attempts: Number(attempts.value),
          max_delivery_age_hours: Number(age.value),
        }),
        "Save schedule",
        element(
          "div",
          { class: "row" },
          labelled("Tick every (s)", tick),
          labelled("Delivery attempts", attempts),
          labelled("Give up after (hours)", age),
        ),
      ),
    ),
    element("h3", null, "Channels"),
  ];
  if (!reminders.channels.length) {
    parts.push(notice("info", "No channels: reminders are only listed in the web UI. Add “log” to see them in the server journal, or a webhook (ntfy, Home Assistant, …)."));
  }
  for (const channel of reminders.channels) {
    const messageArea = element("div");
    parts.push(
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
      ),
    );
  }
  parts.push(sectionCard("Add a channel", null, channelForm(overview, null)));
  return parts;
}

// ---------------------------------------------------------------------------
// General: git identity and ingestion thresholds

function generalTab(overview) {
  const settings = overview.settings;
  const committerName = textInput(settings.committer_name, { required: true });
  const committerEmail = textInput(settings.committer_email, { required: true });
  const ingest = settings.ingest;
  const fields = {
    max_part_chars: ["Characters per model call", 1],
    max_parts: ["Most calls per source", 1],
    max_source_bytes: ["Largest source (bytes)", 1],
    duplicate_similarity: ["Duplicate at similarity ≥", 0.01],
    related_similarity: ["Send to the conflict judge at similarity ≥", 0.01],
    max_neighbors: ["Entries offered to the judge", 1],
    min_confidence: ["Drop extracted items below confidence", 0.01],
  };
  const inputs = Object.fromEntries(
    Object.entries(fields).map(([key, [, step]]) => [key, numberInput(ingest[key], { min: 0, step, required: true })]),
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
        element(
          "div",
          { class: "row" },
          Object.entries(fields).map(([key, [label]]) => labelled(label, inputs[key])),
        ),
      ),
    ),
  ];
}

// ---------------------------------------------------------------------------
// History and audit

async function historyTab(route) {
  const deniedOnly = route.query.has("denied");
  const [history, audit] = await Promise.all([
    api("GET", "/v1/admin/history?limit=100"),
    api("GET", `/v1/admin/audit?limit=200${deniedOnly ? "&outcome=denied" : ""}`),
  ]);
  const denied = checkbox("Denied only", deniedOnly);
  denied.input.addEventListener("change", () =>
    navigate(routeHref("admin/history", { denied: denied.input.checked })),
  );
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
    element("div", { class: "view-header" }, element("h3", null, "Audit log"), denied.label),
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
    tokens: tokensTab,
    models: modelsTab,
    reminders: remindersAdminTab,
    general: generalTab,
  };
  const body = tab === "history" ? await historyTab(route) : builders[tab](overview);
  return element(
    "div",
    { class: "admin" },
    viewHeader(
      "Administration",
      `Changes apply at once and are kept as configuration revisions (now #${overview.revision.revision}).`,
    ),
    overview.problems.length
      ? notice("error", "The server could not use part of its configuration at startup:", element("ul", null, overview.problems.map((problem) => element("li", null, problem))))
      : null,
    tabs,
    element("datalist", { id: "entry-types" }),
    body,
  );
}

VIEWS.admin = adminView;
