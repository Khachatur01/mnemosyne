// Mnemosyne web UI: the administration section. Every change goes through
// `POST api/v1/admin/actions` and takes effect at once on the server. Builds
// on the helpers in app.js; like it, adds all text through `element()` and
// never through `innerHTML`.
//
// Forms offer only what the server would accept: choices come from the
// server's own catalog (adapters, tasks, channel kinds), fields an option
// does not take are hidden, and actions that would be refused are disabled
// with the reason next to them. The server checks everything again.
"use strict";

const ADMIN_TABS = [
  ["types", "Entry types"],
  ["models", "Models"],
  ["reminders", "Reminders"],
  ["general", "General"],
  ["history", "History"],
];

const TASK_HINTS = {
  chat: "Reads text: extracts entries from ingested sources, checks proposals for duplicates and contradictions, and drafts merged text.",
  agent: "Conversations with tools: the assistant in the web app and the Telegram bot. Leave empty to use the chat models.",
  embed: "Vectors for search by meaning and near-duplicate detection. Changing it re-indexes the vault.",
  transcribe:
    "Speech to text: voice messages and audio files sent to the Telegram bot, the Ingest page or `ingest_file`. Any OpenAI-compatible `/audio/transcriptions` server: OpenAI or Groq (`whisper-1`, `whisper-large-v3`), or locally whisper.cpp's `whisper-server` or speaches.",
};

/** What a provider's adapter must offer to serve a task, and how to say so. */
const TASK_CAPABILITIES = {
  chat: ["serves_chat", "serves chat"],
  agent: ["serves_chat", "serves chat"],
  embed: ["serves_embeddings", "makes embeddings"],
  transcribe: ["serves_transcription", "transcribes speech"],
};

/** The adapter capability a task needs; unknown tasks are taken as chat. */
function taskCapability(task) {
  return TASK_CAPABILITIES[task] || TASK_CAPABILITIES.chat;
}

/** Whether a task's routes take the chat options (longest answer, reasoning effort). */
function takesChatOptions(task) {
  return taskCapability(task)[0] === "serves_chat";
}

// ---------------------------------------------------------------------------
// Plumbing

async function administer(action) {
  const outcome = await api("POST", "/v1/admin/actions", action);
  setFlash(
    "success",
    outcome.revision ? `${outcome.summary}. Configuration revision ${outcome.revision}.` : `${outcome.summary}.`,
  );
  // Entry types and reminders may have changed; the session lists both.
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

const IDENTIFIER_PATTERN = "[a-z0-9][a-z0-9._\\-]*";
const IDENTIFIER_HINT = "Lowercase letters, digits, “.”, “_” or “-”.";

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
  const dueDates = checkbox("Due dates: entries can have a due date, be completed, and get reminders", definition ? definition.due_dates : false);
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
    labelled("Description", description, "Shown in pickers, and to the model when it extracts entries."),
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

/** A task's routes in order, whether stored as a list (chat, agent, transcribe) or one route (`embed`). */
function taskRoutes(overview, task) {
  const stored = overview.settings.llm.tasks[task];
  if (!stored) {
    return [];
  }
  return Array.isArray(stored) ? stored : [stored];
}

/** One model in a task's list: provider, model and the options its adapter takes. */
function routeEditor(overview, task, capable, route) {
  const isEmbed = task === "embed";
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
      // Embedding models first for the embed task and speech models first
      // for transcribe; providers list every kind together.
      const preferred = isEmbed ? /embed/i : task === "transcribe" ? /whisper/i : null;
      const models = preferred ? [...listed].sort((a, b) => Number(preferred.test(b)) - Number(preferred.test(a))) : listed;
      offer(models, models.length ? `${name} offers ${models.length} model${models.length === 1 ? "" : "s"}.` : `${name} listed no models; type one under Other.`);
    } catch (error) {
      offer([], `Could not ask ${name} for its models (${error.message}); type one under Other.`);
    }
  };
  const sync = () => {
    const descriptor = adapterById(overview, overview.settings.llm.providers[provider.value].adapter);
    fillModels(provider.value);
    maxTokensLabel.hidden = !takesChatOptions(task) || !descriptor.max_output_tokens;
    effortLabel.hidden = !takesChatOptions(task) || !descriptor.reasoning_effort;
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

/** A task's models in order, only from providers that can serve it. Chat and
 *  transcription routes take fallbacks; embedding routes take one model. */
function routeRow(overview, task) {
  const routes = taskRoutes(overview, task);
  const isEmbed = task === "embed";
  const [capability, capabilityText] = taskCapability(task);
  const capable = Object.entries(overview.settings.llm.providers).filter(([, provider]) => {
    const descriptor = adapterById(overview, provider.adapter);
    return descriptor && Boolean(descriptor[capability]);
  });
  const routed = routes.map((route) => `${route.provider} · ${route.model}`);
  const heading = element(
    "h3",
    null,
    task,
    " ",
    routed.length ? badge(routed[0], "accent") : badge(task === "agent" ? "uses the chat models" : "not routed"),
    routed.length > 1 ? badge(`+${routed.length - 1} fallback${routed.length > 2 ? "s" : ""}`) : null,
  );
  const hint = element("p", { class: "hint" }, TASK_HINTS[task] || "");
  const unroutedNote =
    !routed.length && task === "transcribe"
      ? element("p", { class: "hint" }, "Not routed: audio files and voice notes are refused until a model is listed here.")
      : null;
  if (!capable.length) {
    return element("article", { class: "card" }, heading, hint, unroutedNote, element("p", { class: "hint" }, `No provider can serve this task yet; add one that ${capabilityText}.`));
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
    unroutedNote,
    element(
      "p",
      { class: "hint" },
      isEmbed
        ? "One model: vectors from different models cannot be compared, so there is no fallback."
        : `Models are tried in order: when one fails (down, an error, a refusal, an answer cut short), the next one answers. ${task === "agent" ? "No models: the chat models answer." : task === "transcribe" ? "No models: audio files are refused." : "No models leaves the task unavailable."}`,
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
    element("div", { class: "row" }, labelled("Name", nameInput, "Reminder settings pick channels by this name."), labelled("Kind", kind)),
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
      "Reminders are sent on time: the scheduler wakes when the next one is due (a set reminder, a routine's schedule, or the delivery time for commitment reminders). The tick is the longest it waits in between, and when failed deliveries are retried.",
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
// General: owner names, instructions, git identity and ingestion thresholds

// [task, heading, what the instructions steer]
const INSTRUCTION_TASKS = [
  [
    "assistant",
    "Assistant",
    "Conversations: the Assistant in this web app, mnemosyne-cli chat, MCP converse, and the Telegram bot when it has no model or instructions of its own.",
  ],
  [
    "extraction",
    "Extraction",
    "Proposals made from ingested sources: for example what to skip, or how to spell names.",
  ],
];

/** Characters as the server counts them (code points, not UTF-16 units). */
function characterCount(text) {
  return [...text].length;
}

/** One task's instructions: a text area with a live count, Save and Clear, and the built-in prompt. */
function instructionsEditor(overview, task, heading, scope) {
  const stored = (overview.settings.instructions || {})[task] || "";
  const limit = overview.catalog.max_instruction_chars;
  const builtin = (overview.catalog.builtin_prompts || {})[task];
  const messageArea = element("div");
  const textArea = element("textarea", { value: stored, "aria-label": `${heading} instructions`, placeholder: "None: only the built-in prompt applies." });
  const count = element("span", { class: "char-count hint", "aria-live": "polite" });
  const saveButton = element("button", { type: "button", class: "primary" }, "Save");
  const save = guardedButton(saveButton, () => {
    const text = textArea.value;
    if (characterCount(text) > limit) {
      return `Too long: at most ${limit} characters.`;
    }
    if (text === stored) {
      return "Nothing changed.";
    }
    if (!text.trim()) {
      return stored ? "Empty: use Clear to remove the instructions." : "Write some instructions first.";
    }
    return null;
  });
  const sync = () => {
    const length = characterCount(textArea.value);
    count.textContent = `${length} / ${limit} characters`;
    count.classList.toggle("over", length > limit);
    save.sync();
  };
  textArea.addEventListener("input", sync);
  sync();
  saveButton.addEventListener("click", () => {
    busy(saveButton, messageArea, () => administer({ action: "set_instructions", task, text: textArea.value })).finally(sync);
  });
  return element(
    "div",
    { class: "stack" },
    element("h4", null, heading),
    element("p", { class: "hint" }, scope),
    labelled("Your instructions", textArea),
    count,
    element(
      "div",
      { class: "actions" },
      save.element,
      actionButton("Clear", { action: "set_instructions", task }, {
        tone: "danger",
        messageArea,
        blockedBecause: stored ? null : "None set.",
        confirm: `Clear the ${heading.toLowerCase()} instructions? Only the built-in prompt will apply.`,
      }),
    ),
    messageArea,
    details(
      "Built-in prompt",
      false,
      builtin ? element("pre", { class: "prompt-text" }, builtin) : element("p", { class: "hint" }, "The server did not send its built-in prompt."),
    ),
  );
}

function instructionsCard(overview) {
  return sectionCard(
    "Instructions",
    "Your own text for the model, added after the built-in prompt. The built-in rules always hold: instructions can steer the model, not lift them.",
    INSTRUCTION_TASKS.map(([task, heading, scope]) => instructionsEditor(overview, task, heading, scope)),
  );
}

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
  const ownerNames = listEditor(settings.owner_names, "Sam", "Add name");
  return [
    sectionCard(
      "Owner names",
      "Names the owner goes by in sources, so extraction can tell the owner's own statements from others'. Ingest may add more per source.",
      actionForm(
        { class: "stack" },
        () => ({ action: "set_owner_names", names: ownerNames.values() }),
        "Save",
        labelled("Names", ownerNames.element),
      ),
    ),
    instructionsCard(overview),
    sectionCard(
      "Git identity",
      "Author of the commits the service makes in the vault repository.",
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
// History

async function historyTab(route) {
  const history = await api("GET", `/v1/admin/history?limit=${PAGE_SIZE}&offset=${offsetFrom(route, "history_offset")}`);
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
          element("div", { class: "meta" }, element("span", null, formatTimestamp(revision.created_at))),
        ),
      ),
    ),
    pager(history.page, history.revisions.length, "history_offset"),
  ];
}

// ---------------------------------------------------------------------------
// The view

async function adminView(route) {
  const tab = ADMIN_TABS.some(([name]) => name === route.segments[0]) ? route.segments[0] : ADMIN_TABS[0][0];
  const tabs = element(
    "nav",
    { class: "tabs", "aria-label": "Administration" },
    ADMIN_TABS.map(([name, text]) => element("a", { href: `#/admin/${name}`, "aria-current": name === tab ? "page" : null }, text)),
  );
  const overview = await api("GET", "/v1/admin");
  const builders = {
    types: typesTab,
    models: modelsTab,
    reminders: remindersAdminTab,
    general: generalTab,
  };
  const body = tab === "history" ? await historyTab(route) : builders[tab](overview);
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
