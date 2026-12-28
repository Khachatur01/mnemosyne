// View 5: Settings — 5 clean sub-tabs:
//   1. Models & Routes (providers with allow_sensitive + 8 explicit ordered routes + live model fetch)
//   2. Triggers & Notifications (owner prefs + delivery channels + scheduler tick + attention events)
//   3. Entry Types (identifiable + tracked_fields)
//   4. Export & Capture Jobs (Obsidian bundle/tar + JSON snapshot + capture jobs + bulk file capture)
//   5. General & History (owner names + instructions + capture settings + config revisions)

import {
  MAX_FILE_BYTES,
  MAX_LEAD_DAYS,
  api,
  apiUpload,
  badge,
  browserTimeZone,
  buildTarArchive,
  busy,
  checkbox,
  confirmDialog,
  details,
  downloadBlob,
  el,
  emptyState,
  errorNotice,
  formatFileSize,
  formatTimestamp,
  isAudioFile,
  labelled,
  listEditor,
  localToday,
  notice,
  offsetFrom,
  openModal,
  pager,
  select,
  setChildren,
  spinnerNotice,
  state,
  svgIcon,
  toast,
  viewHeader,
} from "../core.js";

const SETTINGS_TABS = [
  ["models", "Models & Routes"],
  ["notifications", "Triggers & Notifications"],
  ["types", "Entry Types"],
  ["export", "Export & Capture Jobs"],
  ["general", "General & History"],
];

const TASK_HINTS = {
  capture: "Extracts entities, notes, table rows, and triggers into ChangeSets.",
  plan: "Plans deterministic SQL queries, dossiers, briefings, and searches for Ask.",
  ask: "Synthesizes cited natural-language answers in Ask.",
  analyze: "Synthesizes insights for Analyze presets (1:1 brief, budget vs actual, patterns).",
  agent: "Tool-calling assistant for Ask → Chat and the Telegram bot.",
  vision: "Reads images and visual attachments when vision tasks run.",
  transcribe: "Speech-to-text for voice notes and audio uploads.",
  embed: "Vector embeddings for semantic search (skipped for sensitive items unless allow_sensitive is enabled).",
};

const TASK_CAPABILITIES = {
  capture: ["serves_chat", "chat"],
  plan: ["serves_chat", "chat"],
  ask: ["serves_chat", "chat"],
  analyze: ["serves_chat", "chat"],
  agent: ["serves_chat", "chat"],
  vision: ["serves_chat", "chat"],
  embed: ["serves_embeddings", "embeddings"],
  transcribe: ["serves_transcription", "transcription"],
};

const IDENTIFIER_PATTERN = "[a-z0-9][a-z0-9._\\-]*";

async function administer(action) {
  const outcome = await api("POST", "/v1/admin/actions", action);
  toast("success", outcome.revision ? `${outcome.summary} (rev #${outcome.revision})` : outcome.summary);
  state.session = await api("GET", "/v1/session");
  state.render();
  return outcome;
}

function adapterById(overview, id) {
  return overview.catalog.adapters.find((a) => a.id === id);
}

function taskRoutes(overview, task) {
  const stored = overview.settings.llm.tasks[task];
  if (!stored) return [];
  return Array.isArray(stored) ? stored : [stored];
}

function secretInput(stored, placeholder) {
  return el("input", {
    type: "password",
    autocomplete: "new-password",
    spellcheck: "false",
    placeholder: stored ? "Stored. Type to replace it." : placeholder || "Optional",
  });
}

function secretUpdate(input, clearBox) {
  if (clearBox && clearBox.input.checked) return "clear";
  return input.value.trim() ? { set: input.value.trim() } : undefined;
}

// ---------------------------------------------------------------------------
// Sub-tab 1: Models & 8 Explicit Routes

const providerModelLists = new Map();

function fetchProviderModels(name) {
  if (!providerModelLists.has(name)) {
    const p = api("GET", `/v1/admin/providers/${encodeURIComponent(name)}/models`).then((r) => r.models || []);
    p.catch(() => providerModelLists.delete(name));
    providerModelLists.set(name, p);
  }
  return providerModelLists.get(name);
}

function openProviderModal(overview, name, existing) {
  const stored = name ? overview.stored_secrets.includes(`provider:${name}:api_key`) : false;
  const nameInput = el("input", { type: "text", class: "path", value: name || "", required: true, pattern: IDENTIFIER_PATTERN, maxlength: 64, readonly: Boolean(name), placeholder: "local" });
  const adapterSel = select(
    overview.catalog.adapters.map((d) => [d.id, d.label]),
    existing ? existing.adapter : overview.catalog.adapters[0].id,
  );
  const adapterHint = el("span", { class: "hint" });
  const baseUrlInput = el("input", { type: "url", value: existing && existing.base_url ? existing.base_url : "" });
  const baseUrlWrap = labelled("Base URL", baseUrlInput);
  const apiKeyInput = secretInput(stored, "Optional");
  const clearKeyBox = checkbox("Remove stored API key", false);
  const apiKeyWrap = el("div", { class: "stack-sm" }, labelled("API Key", apiKeyInput, "Sealed with AES-256-GCM; never displayed."), stored ? clearKeyBox.label : null);

  const allowSensitive = checkbox("Allow sensitive data (permits sensitive entries, captures, tables, and audio)", Boolean(existing && existing.allow_sensitive));
  const unlimited = Boolean(existing) && (existing.timeout_seconds === null || existing.timeout_seconds === undefined);
  const timeoutInput = el("input", { type: "number", min: 1, max: 86400, value: existing && !unlimited ? String(existing.timeout_seconds) : "120" });
  const noTimeoutBox = checkbox("No timeout (for slow local hardware)", unlimited);
  const syncTimeout = () => {
    timeoutInput.disabled = noTimeoutBox.input.checked;
  };
  noTimeoutBox.input.addEventListener("change", syncTimeout);
  syncTimeout();
  const retriesInput = el("input", { type: "number", min: 0, max: 10, value: existing ? String(existing.max_retries) : "2" });
  const connWrap = el("div", { class: "stack-sm" }, el("div", { class: "row" }, labelled("Timeout (s)", timeoutInput), labelled("Max retries", retriesInput)), noTimeoutBox.label);
  const optionsArea = el("div", { class: "stack-sm" });
  let optionBoxes = [];

  const sync = () => {
    const desc = adapterById(overview, adapterSel.value);
    adapterHint.textContent = desc.description;
    baseUrlWrap.hidden = desc.base_url === "unused";
    baseUrlInput.required = desc.base_url === "required";
    baseUrlInput.placeholder = desc.default_base_url || "http://127.0.0.1:11434/v1";
    apiKeyWrap.hidden = desc.api_key === "unused";
    apiKeyInput.required = desc.api_key === "required" && !stored;
    connWrap.hidden = !desc.networked;
    optionBoxes = desc.options.map((opt) => {
      const cur = existing && existing.adapter === desc.id && existing.options && opt.key in existing.options ? existing.options[opt.key] : opt.default;
      return { key: opt.key, ...checkbox(`${opt.label} — ${opt.description}`, cur) };
    });
    setChildren(optionsArea, optionBoxes.map((b) => b.label));
  };
  adapterSel.addEventListener("change", sync);
  sync();

  const msg = el("div");
  const submit = el("button", { type: "submit", class: "primary" }, name ? "Save Provider" : "Add Provider");

  const form = el(
    "form",
    {
      class: "stack",
      onsubmit: (e) => {
        e.preventDefault();
        busy(submit, msg, async () => {
          const desc = adapterById(overview, adapterSel.value);
          const action = {
            action: "put_model_provider",
            name: nameInput.value.trim(),
            adapter: desc.id,
            allow_sensitive: allowSensitive.input.checked,
          };
          if (desc.base_url !== "unused" && baseUrlInput.value.trim()) action.base_url = baseUrlInput.value.trim();
          if (desc.networked) {
            if (noTimeoutBox.input.checked) action.no_timeout = true;
            else if (timeoutInput.value.trim()) action.timeout_seconds = Number(timeoutInput.value);
            if (retriesInput.value.trim()) action.max_retries = Number(retriesInput.value);
          }
          if (desc.api_key !== "unused") {
            const keyUpdate = secretUpdate(apiKeyInput, stored ? clearKeyBox : null);
            if (keyUpdate !== undefined) action.api_key = keyUpdate;
          }
          const opts = Object.fromEntries(optionBoxes.map((b) => [b.key, b.input.checked]));
          if (Object.keys(opts).length) action.options = opts;
          modal.close();
          await administer(action);
        });
      },
    },
    el("div", { class: "row" }, labelled("Name", nameInput), labelled("Adapter", el("div", { class: "stack-sm" }, adapterSel, adapterHint))),
    baseUrlWrap,
    apiKeyWrap,
    allowSensitive.label,
    connWrap,
    optionsArea,
    msg,
    el("div", { class: "actions end" }, submit),
  );

  const modal = openModal({ title: name ? `Edit Provider: ${name}` : "Add Model Provider", body: form });
}

const OTHER_MODEL = "\u0000other";

function buildRouteTargetRow(overview, task, capable, initialRoute) {
  const isEmbed = task === "embed";
  const [cap] = TASK_CAPABILITIES[task] || TASK_CAPABILITIES.capture;
  const isChat = cap === "serves_chat";
  const providerSel = select(
    capable.map(([n, c]) => [n, `${n} (${adapterById(overview, c.adapter).label})`]),
    initialRoute ? initialRoute.provider : capable[0][0],
  );
  const modelSel = el("select", { "aria-label": "Model" });
  const otherModel = el("input", { type: "text", placeholder: "Custom model name", hidden: true });
  const modelHint = el("span", { class: "hint" });
  const maxTokens = el("input", { type: "number", min: 1, placeholder: "default", value: initialRoute && initialRoute.max_output_tokens ? String(initialRoute.max_output_tokens) : "" });
  const effortSel = select([["", "default"], ...overview.catalog.reasoning_efforts.map((v) => [v, v])], initialRoute && initialRoute.reasoning_effort ? initialRoute.reasoning_effort : "");
  const dimsInput = el("input", { type: "number", min: 8, placeholder: "default", value: initialRoute && initialRoute.dimensions ? String(initialRoute.dimensions) : "" });

  const maxTokensWrap = labelled("Max output tokens", maxTokens);
  const effortWrap = labelled("Reasoning effort", effortSel);
  const dimsWrap = labelled("Vector dimensions", dimsInput);
  const adv = details("Model options", false, el("div", { class: "row" }, maxTokensWrap, effortWrap, dimsWrap));

  const syncOther = () => {
    otherModel.hidden = modelSel.value !== OTHER_MODEL;
    otherModel.required = !otherModel.hidden;
  };
  modelSel.addEventListener("change", syncOther);

  let ticket = 0;
  const loadModels = async (provName) => {
    const id = ++ticket;
    const current = initialRoute && initialRoute.provider === provName ? initialRoute.model : "";
    setChildren(modelSel, el("option", { value: "" }, "Fetching models…"));
    modelSel.disabled = true;
    try {
      const list = await fetchProviderModels(provName);
      if (id !== ticket) return;
      const pref = isEmbed ? /embed/i : task === "transcribe" ? /whisper/i : null;
      const sorted = pref ? [...list].sort((a, b) => Number(pref.test(b)) - Number(pref.test(a))) : list;
      const opts = sorted.map((m) => [m, m]);
      if (current && !sorted.includes(current)) opts.unshift([current, `${current} (current)`]);
      opts.push([OTHER_MODEL, "Other (type manually)…"]);
      setChildren(modelSel, opts.map(([v, label]) => el("option", { value: v }, label)));
      modelSel.value = current || (sorted[0] || OTHER_MODEL);
      modelSel.disabled = false;
      modelHint.textContent = sorted.length ? `${sorted.length} model(s) listed` : "No models listed; type one.";
      syncOther();
    } catch (err) {
      if (id !== ticket) return;
      const opts = [];
      if (current) opts.push([current, `${current} (current)`]);
      opts.push([OTHER_MODEL, "Other (type manually)…"]);
      setChildren(modelSel, opts.map(([v, label]) => el("option", { value: v }, label)));
      modelSel.value = current || OTHER_MODEL;
      modelSel.disabled = false;
      modelHint.textContent = `Could not query provider (${err.message})`;
      syncOther();
    }
  };

  const syncCap = () => {
    const desc = adapterById(overview, overview.settings.llm.providers[providerSel.value].adapter);
    loadModels(providerSel.value);
    maxTokensWrap.hidden = !isChat || !desc.max_output_tokens;
    effortWrap.hidden = !isChat || !desc.reasoning_effort;
    dimsWrap.hidden = !isEmbed || !desc.dimensions;
    adv.hidden = maxTokensWrap.hidden && effortWrap.hidden && dimsWrap.hidden;
  };
  providerSel.addEventListener("change", syncCap);
  syncCap();

  const posSpan = el("span", { class: "badge accent" });
  const btnsHost = el("div", { class: "actions" });
  const item = el(
    "li",
    { class: "route-item block" },
    el(
      "div",
      { class: "row-inline between mb-sm" },
      posSpan,
      btnsHost,
    ),
    el("div", { class: "row" }, labelled("Provider", providerSel), labelled("Model", el("div", { class: "stack-sm" }, modelSel, otherModel, modelHint))),
    adv,
  );

  return {
    element: item,
    posSpan,
    btnsHost,
    spec: () => {
      const s = {
        provider: providerSel.value,
        model: modelSel.value === OTHER_MODEL ? otherModel.value.trim() : modelSel.value,
      };
      if (!maxTokensWrap.hidden && maxTokens.value) s.max_output_tokens = Number(maxTokens.value);
      if (!effortWrap.hidden && effortSel.value) s.reasoning_effort = effortSel.value;
      if (!dimsWrap.hidden && dimsInput.value) s.dimensions = Number(dimsInput.value);
      return s;
    },
  };
}

function buildRouteCard(overview, task) {
  const routes = taskRoutes(overview, task);
  const [cap, capLabel] = TASK_CAPABILITIES[task] || TASK_CAPABILITIES.capture;
  const capable = Object.entries(overview.settings.llm.providers).filter(([, p]) => {
    const d = adapterById(overview, p.adapter);
    return d && Boolean(d[cap]);
  });

  const primaryBadge = routes.length
    ? badge(`${routes[0].provider} / ${routes[0].model}`, "accent")
    : badge("(not configured)", "warning");

  if (!capable.length) {
    return el(
      "article",
      { class: "card stack-sm" },
      el("div", { class: "row-inline between" }, el("strong", null, task), primaryBadge),
      el("p", { class: "hint m-0" }, TASK_HINTS[task] || ""),
      el("p", { class: "hint m-0" }, `Add a ${capLabel}-capable provider above to configure this route.`),
    );
  }

  const list = el("ol", { class: "route-list" });
  const rows = [];
  const addBtn = el("button", { type: "button", class: "small" });
  const saveBtn = el("button", { type: "button", class: "small primary" }, "Save Route");
  const msg = el("div");

  const repaint = () => {
    setChildren(list, rows.map((r) => r.element));
    rows.forEach((r, idx) => {
      r.posSpan.textContent = idx === 0 ? "1. Primary" : `${idx + 1}. Fallback`;
      const move = (delta) => {
        const [item] = rows.splice(idx, 1);
        rows.splice(idx + delta, 0, item);
        repaint();
      };
      setChildren(
        r.btnsHost,
        el("button", { type: "button", class: "small", disabled: idx === 0, title: "Move up", onclick: () => move(-1) }, "↑"),
        el("button", { type: "button", class: "small", disabled: idx === rows.length - 1, title: "Move down", onclick: () => move(1) }, "↓"),
        el(
          "button",
          {
            type: "button",
            class: "small danger",
            onclick: () => {
              rows.splice(idx, 1);
              repaint();
            },
          },
          "×",
        ),
      );
    });
    addBtn.textContent = rows.length ? "+ Add fallback model" : "+ Add model";
  };

  addBtn.addEventListener("click", () => {
    rows.push(buildRouteTargetRow(overview, task, capable, null));
    repaint();
  });
  for (const r of routes) {
    if (overview.settings.llm.providers[r.provider]) {
      rows.push(buildRouteTargetRow(overview, task, capable, r));
    }
  }
  repaint();

  saveBtn.addEventListener("click", () =>
    busy(saveBtn, msg, async () => {
      await administer({ action: "route_task", task, targets: rows.map((r) => r.spec()) });
    }),
  );

  return el(
    "article",
    { class: "card stack-sm" },
    el("div", { class: "row-inline between" }, el("strong", null, task), primaryBadge),
    el("p", { class: "hint m-0" }, TASK_HINTS[task] || ""),
    list,
    el("div", { class: "row-inline between" }, addBtn, saveBtn),
    msg,
  );
}

function modelsTab(overview) {
  providerModelLists.clear();
  const providers = Object.entries(overview.settings.llm.providers || {});
  const addProvBtn = el("button", { type: "button", class: "small primary", onclick: () => openProviderModal(overview, null, null) }, svgIcon("plus", 13), "Add Provider");

  const providerCards = providers.length
    ? providers.map(([name, prov]) => {
        const desc = adapterById(overview, prov.adapter);
        const hasKey = overview.stored_secrets.includes(`provider:${name}:api_key`);
        const routedTasks = overview.catalog.tasks.filter((t) => taskRoutes(overview, t).some((r) => r.provider === name));
        const msg = el("div");
        const quickSensitive = checkbox("Allow sensitive data", Boolean(prov.allow_sensitive));
        quickSensitive.input.addEventListener("change", () =>
          busy(quickSensitive.input, msg, async () => {
            await administer({
              action: "put_model_provider",
              name,
              adapter: prov.adapter,
              base_url: prov.base_url || undefined,
              allow_sensitive: quickSensitive.input.checked,
              options: prov.options && Object.keys(prov.options).length ? prov.options : undefined,
            });
          }),
        );

        const removeBtn = el(
          "button",
          {
            type: "button",
            class: "small danger",
            disabled: routedTasks.length > 0,
            title: routedTasks.length ? `Used by: ${routedTasks.join(", ")}` : "Remove provider",
            onclick: async () => {
              if (await confirmDialog({ title: "Remove provider?", message: `Remove provider “${name}” and its stored API key?` })) {
                await busy(removeBtn, msg, () => administer({ action: "remove_model_provider", name }));
              }
            },
          },
          "Remove",
        );

        return el(
          "article",
          { class: "card stack-sm" },
          el(
            "div",
            { class: "row-inline between" },
            el("strong", null, name),
            el(
              "div",
              { class: "row-inline" },
              badge(desc ? desc.label : prov.adapter, "accent"),
              prov.allow_sensitive ? badge("allow_sensitive", "sensitive", "lock") : null,
              hasKey ? badge("API key stored", "success") : null,
            ),
          ),
          prov.base_url ? el("div", { class: "path hint" }, prov.base_url) : null,
          el(
            "div",
            { class: "row-inline between" },
            quickSensitive.label,
            el(
              "div",
              { class: "actions" },
              el("button", { type: "button", class: "small", onclick: () => openProviderModal(overview, name, prov) }, "Edit"),
              removeBtn,
            ),
          ),
          msg,
        );
      })
    : [emptyState("No model providers configured", "Add a local Ollama/llama.cpp server or cloud API provider.")];

  return [
    el("div", { class: "section-head" }, el("h3", null, "Model Providers"), addProvBtn),
    ...providerCards,
    el("div", { class: "section-head" }, el("h3", null, "Explicit Task Routes (Zero Cross-Route Fallbacks)")),
    el("p", { class: "hint" }, "Each task uses only the ordered targets listed below. Sensitive operations filter to providers with allow_sensitive enabled."),
    ...overview.catalog.tasks.map((task) => buildRouteCard(overview, task)),
  ];
}

// ---------------------------------------------------------------------------
// Sub-tab 2: Notifications & Channels

function openChannelModal(overview, channel) {
  const name = channel ? channel.name : null;
  const stored = name ? overview.stored_secrets.includes(`channel:${name}:bearer_token`) : false;
  const nameInput = el("input", { type: "text", class: "path", value: name || "", required: true, pattern: IDENTIFIER_PATTERN, maxlength: 64, readonly: Boolean(name), placeholder: "journal" });
  const kindSel = select(
    overview.catalog.channel_kinds.map((k) => [k, k === "log" ? "log (server journal)" : "webhook (HTTP POST)"]),
    channel ? channel.kind : "log",
  );
  const urlInput = el("input", { type: "url", value: channel && channel.url ? channel.url : "", placeholder: "https://hooks.example.org/mnemosyne" });
  const tokenInput = secretInput(stored, "Optional bearer token");
  const clearToken = checkbox("Remove stored token", false);
  const timeoutInput = el("input", { type: "number", min: 1, max: 600, value: channel ? String(channel.timeout_seconds) : "10" });
  const webhookWrap = el("div", { class: "stack-sm" }, labelled("URL", urlInput), labelled("Bearer token", tokenInput), stored ? clearToken.label : null, labelled("Timeout (s)", timeoutInput));

  const sync = () => {
    webhookWrap.hidden = kindSel.value !== "webhook";
    urlInput.required = kindSel.value === "webhook";
  };
  kindSel.addEventListener("change", sync);
  sync();

  const msg = el("div");
  const submit = el("button", { type: "submit", class: "primary" }, name ? "Save Channel" : "Add Channel");
  const form = el(
    "form",
    {
      class: "stack",
      onsubmit: (e) => {
        e.preventDefault();
        busy(submit, msg, async () => {
          const action =
            kindSel.value === "webhook"
              ? {
                  action: "put_channel",
                  name: nameInput.value.trim(),
                  kind: "webhook",
                  url: urlInput.value.trim(),
                  timeout_seconds: timeoutInput.value ? Number(timeoutInput.value) : undefined,
                  bearer_token: secretUpdate(tokenInput, stored ? clearToken : null),
                }
              : { action: "put_channel", name: nameInput.value.trim(), kind: "log" };
          modal.close();
          await administer(action);
        });
      },
    },
    el("div", { class: "row" }, labelled("Name", nameInput), labelled("Kind", kindSel)),
    webhookWrap,
    msg,
    el("div", { class: "actions end" }, submit),
  );
  const modal = openModal({ title: name ? `Edit Channel: ${name}` : "Add Delivery Channel", body: form });
}

async function notificationsTab(overview) {
  const parts = [];

  if (state.session && state.session.triggers_available) {
    const view = await api("GET", "/v1/notifications/preferences");
    const pref = view.preference;
    const enabledBox = checkbox("Enable scheduled notifications", view.source === "default" ? true : pref.enabled);
    const channelBoxes = (view.available_channels || []).map((ch) => ({ ch, ...checkbox(ch, pref.channels.includes(ch)) }));
    const leadChoices = pref.lead_days.reduce((acc, n) => (acc.includes(n) ? acc : [...acc, n].sort((a, b) => a - b)), [1, 2, 3, 5, 7, 14, 30, 60, 90]);
    const leadBoxes = leadChoices.map((d) => ({ d, ...checkbox(d === 1 ? "1 day" : `${d} days`, pref.lead_days.includes(d)) }));
    const syncLead = () => {
      const count = leadBoxes.filter((b) => b.input.checked).length;
      for (const b of leadBoxes) b.input.disabled = !b.input.checked && count >= MAX_LEAD_DAYS;
    };
    leadBoxes.forEach((b) => b.input.addEventListener("change", syncLead));
    syncLead();

    const deliverAt = el("input", { type: "time", value: pref.deliver_at, required: true, step: 60 });
    const zone = view.source === "default" ? browserTimeZone() : pref.timezone;
    let zones = [];
    try {
      zones = Intl.supportedValuesOf("timeZone");
    } catch {
      zones = ["UTC"];
    }
    if (!zones.includes(zone)) zones = [zone, ...zones];
    const tzSel = select(zones.map((z) => [z, z.replaceAll("_", " ")]), zone);
    const msg = el("div");
    const saveBtn = el("button", { type: "submit", class: "primary small" }, "Save Preferences");

    parts.push(
      el(
        "form",
        {
          class: "card stack",
          onsubmit: (e) => {
            e.preventDefault();
            busy(saveBtn, msg, async () => {
              await api("PUT", "/v1/notifications/preferences", {
                enabled: enabledBox.input.checked,
                channels: channelBoxes.filter((b) => b.input.checked).map((b) => b.ch),
                lead_days: leadBoxes.filter((b) => b.input.checked).map((b) => b.d),
                deliver_at: deliverAt.value.slice(0, 5),
                timezone: tzSel.value,
              });
              toast("success", "Notification preferences saved.");
              state.render();
            });
          },
        },
        el("h3", null, "Owner Notification Preferences"),
        enabledBox.label,
        el("div", { class: "stack-sm" }, el("strong", { class: "label-sm" }, "Channels"), channelBoxes.length ? el("div", { class: "pill-bar" }, channelBoxes.map((b) => b.label)) : el("span", { class: "hint" }, "Add a delivery channel below.")),
        el("div", { class: "stack-sm" }, el("strong", { class: "label-sm" }, `Deadline lead days (max ${MAX_LEAD_DAYS})`), el("div", { class: "pill-bar" }, leadBoxes.map((b) => b.label))),
        el("div", { class: "row" }, labelled("Delivery time", deliverAt), labelled("Time zone", tzSel)),
        msg,
        el("div", { class: "actions" }, saveBtn),
      ),
    );
  }

  // Delivery Channels
  const triggers = overview.settings.triggers;
  const addChBtn = el("button", { type: "button", class: "small primary", onclick: () => openChannelModal(overview, null) }, svgIcon("plus", 13), "Add Channel");
  parts.push(el("div", { class: "section-head" }, el("h3", null, "Delivery Channels"), addChBtn));
  if (!triggers.channels.length) {
    parts.push(emptyState("No delivery channels", "Add a log channel (server journal) or webhook channel."));
  } else {
    for (const ch of triggers.channels) {
      const msg = el("div");
      parts.push(
        el(
          "article",
          { class: "card row-inline between" },
          el(
            "div",
            null,
            el("strong", null, ch.name),
            " ",
            badge(ch.kind, "accent"),
            ch.url ? el("div", { class: "path hint" }, ch.url) : null,
          ),
          el(
            "div",
            { class: "actions" },
            el("button", { type: "button", class: "small", onclick: () => openChannelModal(overview, ch) }, "Edit"),
            el(
              "button",
              {
                type: "button",
                class: "small danger",
                onclick: async () => {
                  if (await confirmDialog({ title: "Remove channel?", message: `Remove delivery channel “${ch.name}”?` })) {
                    await busy(null, msg, () => administer({ action: "remove_channel", name: ch.name }));
                  }
                },
              },
              "Remove",
            ),
          ),
          msg,
        ),
      );
    }
  }

  // Scheduler tick
  const tickInput = el("input", { type: "number", min: 1, max: 86400, value: String(triggers.tick_seconds), required: true });
  const attemptsInput = el("input", { type: "number", min: 1, max: 100, value: String(triggers.max_attempts), required: true });
  const ageInput = el("input", { type: "number", min: 1, max: 8760, value: String(triggers.max_delivery_age_hours), required: true });
  const schedMsg = el("div");
  const schedSave = el("button", { type: "submit", class: "small primary" }, "Save Schedule");
  parts.push(
    el(
      "form",
      {
        class: "card stack",
        onsubmit: (e) => {
          e.preventDefault();
          busy(schedSave, schedMsg, () =>
            administer({
              action: "update_triggers",
              tick_seconds: Number(tickInput.value),
              max_attempts: Number(attemptsInput.value),
              max_delivery_age_hours: Number(ageInput.value),
            }),
          );
        },
      },
      el("h3", null, "Scheduler Timing"),
      el("div", { class: "row" }, labelled("Tick interval (s)", tickInput), labelled("Max attempts", attemptsInput), labelled("Max delivery age (h)", ageInput)),
      schedMsg,
      el("div", { class: "actions" }, schedSave),
    ),
  );

  // Recent attention events
  try {
    const attention = await api("GET", "/v1/attention/events?limit=20&offset=0");
    const events = attention.events || [];
    parts.push(el("div", { class: "section-head" }, el("h3", null, "Recent Attention Events")));
    if (!events.length) {
      parts.push(emptyState("No attention events yet", "Fired trigger deliveries and notifications will appear here."));
    } else {
      for (const evt of events) {
        parts.push(
          el(
            "article",
            { class: "card stack-sm" },
            el(
              "div",
              { class: "row-inline between" },
              el("strong", null, evt.title),
              el("div", { class: "row-inline" }, badge(evt.condition_kind, "accent"), badge(evt.delivery_mode)),
            ),
            evt.body ? el("p", { class: "hint m-0" }, evt.body) : null,
            el(
              "div",
              { class: "meta" },
              el("span", null, formatTimestamp(evt.fired_at)),
              ...(evt.attempts || []).map((a) => badge(`${a.channel_name}: ${a.status}`, a.status === "sent" ? "success" : "warning")),
            ),
          ),
        );
      }
    }
  } catch (err) {
    parts.push(errorNotice(err));
  }

  return parts;
}

// ---------------------------------------------------------------------------
// Sub-tab 3: Entry Types (identifiable & tracked_fields)

function openEntryTypeModal(def) {
  const isNew = !def;
  const nameInput = el("input", { type: "text", class: "path", value: def ? def.name : "", required: true, pattern: IDENTIFIER_PATTERN, maxlength: 64, readonly: !isNew, placeholder: "vendor" });
  const folderInput = el("input", { type: "text", class: "path", value: def ? def.folder : "", required: true, pattern: IDENTIFIER_PATTERN, maxlength: 64, placeholder: "vendors" });
  const descInput = el("input", { type: "text", value: def ? def.description : "", required: true, maxlength: 300, placeholder: "Suppliers and contractors" });
  const extractableBox = checkbox("Extractable (Capture may propose this type)", def ? def.extractable : true);
  const identifiableBox = checkbox("Identifiable Entity (enables alias resolution, merges & temporal field history)", def ? Boolean(def.identifiable) : false);

  const trackedHost = el("div", { class: "stack-sm" });
  const addTrackedRow = (spec = { name: "", track_history: true, match_key: false }) => {
    const fname = el("input", { type: "text", class: "path", value: spec.name || "", placeholder: "field_name" });
    const histBox = checkbox("History", Boolean(spec.track_history));
    const matchBox = checkbox("Match key", Boolean(spec.match_key));
    const rmBtn = el("button", { type: "button", class: "small icon-btn", onclick: () => row.remove() }, svgIcon("close", 13));
    const row = el("div", { class: "row-inline" }, el("div", { class: "grow" }, fname), histBox.label, matchBox.label, rmBtn);
    trackedHost.append(row);
  };
  for (const tf of (def && def.tracked_fields) || []) {
    addTrackedRow(tf);
  }
  const addTfBtn = el("button", { type: "button", class: "small", onclick: () => addTrackedRow() }, svgIcon("plus", 13), "Add tracked field");

  const msg = el("div");
  const submit = el("button", { type: "submit", class: "primary" }, isNew ? "Add Type" : "Save Type");

  const form = el(
    "form",
    {
      class: "stack",
      onsubmit: (e) => {
        e.preventDefault();
        busy(submit, msg, async () => {
          const tracked_fields = [...trackedHost.children]
            .map((row) => {
              const inputs = row.querySelectorAll("input");
              const n = inputs[0].value.trim();
              if (!n) return null;
              return { name: n, track_history: inputs[1].checked, match_key: inputs[2].checked };
            })
            .filter(Boolean);
          modal.close();
          await administer({
            action: "put_entry_type",
            name: nameInput.value.trim(),
            folder: folderInput.value.trim(),
            description: descInput.value.trim(),
            extractable: extractableBox.input.checked,
            identifiable: identifiableBox.input.checked,
            tracked_fields,
          });
        });
      },
    },
    el("div", { class: "row" }, labelled("Name", nameInput), labelled("Export folder", folderInput)),
    labelled("Description", descInput),
    extractableBox.label,
    identifiableBox.label,
    el("div", { class: "stack-sm" }, el("strong", { class: "label-sm" }, "Tracked fields"), trackedHost, el("div", null, addTfBtn)),
    msg,
    el("div", { class: "actions end" }, submit),
  );
  const modal = openModal({ title: isNew ? "Add Entry Type" : `Edit Type: ${def.name}`, body: form });
}

function typesTab(overview) {
  const types = overview.settings.types || [];
  const addBtn = el("button", { type: "button", class: "small primary", onclick: () => openEntryTypeModal(null) }, svgIcon("plus", 13), "Add Entry Type");
  return [
    el("div", { class: "section-head" }, el("h3", null, `Entry Types (${types.length})`), addBtn),
    ...types.map((def) => {
      const msg = el("div");
      const lastOne = types.length <= 1;
      return el(
        "article",
        { class: "card stack-sm" },
        el(
          "div",
          { class: "row-inline between" },
          el("div", { class: "row-inline" }, el("strong", null, def.name), el("span", { class: "path hint" }, `${def.folder}/`)),
          el(
            "div",
            { class: "row-inline" },
            def.identifiable ? badge("identifiable", "accent") : null,
            def.extractable ? badge("extractable", "success") : badge("manual only"),
          ),
        ),
        el("p", { class: "hint m-0" }, def.description),
        def.tracked_fields && def.tracked_fields.length
          ? el(
              "div",
              { class: "pill-bar" },
              def.tracked_fields.map((tf) => badge(`${tf.name}${tf.track_history ? " · history" : ""}${tf.match_key ? " · match" : ""}`)),
            )
          : null,
        el(
          "div",
          { class: "actions" },
          el("button", { type: "button", class: "small", onclick: () => openEntryTypeModal(def) }, "Edit"),
          el(
            "button",
            {
              type: "button",
              class: "small danger",
              disabled: lastOne,
              title: lastOne ? "Keep at least one entry type" : "Remove entry type",
              onclick: async () => {
                if (await confirmDialog({ title: "Remove entry type?", message: `Remove “${def.name}”? Existing entries keep it.` })) {
                  await busy(null, msg, () => administer({ action: "remove_entry_type", name: def.name }));
                }
              },
            },
            "Remove",
          ),
        ),
        msg,
      );
    }),
  ];
}

// ---------------------------------------------------------------------------
// Sub-tab 4: Export & Capture Jobs

async function exportTab() {
  const includeArchived = checkbox("Include archived entries & tables", false);
  const expMsg = el("div");
  const obsidianTarBtn = el("button", { type: "button", class: "primary small" }, svgIcon("download", 13), "Download Obsidian Archive (.tar)");
  const obsidianJsonBtn = el("button", { type: "button", class: "small" }, svgIcon("download", 13), "Download Obsidian Bundle (.json)");
  const jsonBtn = el("button", { type: "button", class: "small" }, svgIcon("download", 13), "Download Full JSON Backup");

  obsidianTarBtn.addEventListener("click", () =>
    busy(obsidianTarBtn, expMsg, async () => {
      const bundle = await api("POST", "/v1/export/obsidian", { include_archived: includeArchived.input.checked });
      const tar = buildTarArchive(bundle.files || []);
      downloadBlob(`mnemosyne-obsidian-${localToday()}.tar`, tar, "application/x-tar");
      toast("success", `Exported ${bundle.entry_count} entries and ${bundle.table_count} tables.`);
    }),
  );
  obsidianJsonBtn.addEventListener("click", () =>
    busy(obsidianJsonBtn, expMsg, async () => {
      const bundle = await api("POST", "/v1/export/obsidian", { include_archived: includeArchived.input.checked });
      downloadBlob(`mnemosyne-obsidian-${localToday()}.json`, JSON.stringify(bundle, null, 2), "application/json");
      toast("success", `Downloaded Obsidian bundle (${bundle.files.length} files).`);
    }),
  );
  jsonBtn.addEventListener("click", () =>
    busy(jsonBtn, expMsg, async () => {
      const snap = await api("POST", "/v1/export/json", { include_archived: includeArchived.input.checked });
      downloadBlob(`mnemosyne-backup-${localToday()}.json`, JSON.stringify(snap, null, 2), "application/json");
      toast("success", `Exported JSON snapshot v${snap.version}.`);
    }),
  );

  const exportCard = el(
    "section",
    { class: "card stack" },
    el("h3", null, "Portable Exports"),
    el("p", { class: "hint m-0" }, "Export your entire world model on demand as Obsidian Markdown + CSV tables or a canonical JSON backup."),
    includeArchived.label,
    el("div", { class: "actions" }, obsidianTarBtn, obsidianJsonBtn, jsonBtn),
    expMsg,
  );

  // Bulk File Capture drawer + Jobs list
  const jobsHost = el("div", { class: "stack-sm" });
  let refreshTimer = null;
  const loadJobs = async () => {
    clearTimeout(refreshTimer);
    try {
      const res = await api("GET", "/v1/capture/jobs?limit=20&offset=0");
      const jobs = res.jobs || [];
      if (!jobs.length) {
        setChildren(jobsHost, emptyState("No background capture jobs", "Upload PDFs, DOCX files, or chat exports via Today or below."));
        return;
      }
      setChildren(
        jobsHost,
        jobs.map((job) => {
          const tone = { queued: "", running: "accent", done: "success", failed: "danger", cancelled: "warning" }[job.state];
          const cancelBtn =
            job.state === "queued" || (job.state === "running" && !job.cancel_requested)
              ? el(
                  "button",
                  {
                    type: "button",
                    class: "small danger",
                    onclick: async () => {
                      await api("DELETE", `/v1/capture/jobs/${encodeURIComponent(job.job_id)}`);
                      loadJobs();
                    },
                  },
                  "Cancel",
                )
              : null;
          const retryBtn = job.retryable
            ? el(
                "button",
                {
                  type: "button",
                  class: "small primary",
                  onclick: (event) =>
                    busy(event.currentTarget, null, async () => {
                      await api("POST", `/v1/capture/jobs/${encodeURIComponent(job.job_id)}/retry`);
                      toast("success", "Capture job queued for retry.");
                      loadJobs();
                    }),
                },
                "Retry",
              )
            : null;
          const retryHint =
            (job.state === "failed" || job.state === "cancelled") && !job.retryable
              ? el("span", { class: "hint" }, "Re-upload to retry")
              : null;
          const csCount = job.report?.changeset_ids?.length || 0;
          const changesetLink = csCount
            ? el(
                "a",
                { href: "#/today", class: "badge accent" },
                `Created ${csCount} ${csCount === 1 ? "ChangeSet" : "ChangeSets"} → Review in Today`,
              )
            : null;
          return el(
            "article",
            { class: "card stack-sm" },
            el(
              "div",
              { class: "row-inline between" },
              el("strong", null, job.source_reference),
              el("div", { class: "row-inline" }, badge(job.state, tone), cancelBtn, retryBtn, retryHint),
            ),
            el("div", { class: "meta" }, el("span", null, `${job.source_kind}`), el("span", null, `${job.parts_done}/${job.parts_total} parts`), el("span", null, formatTimestamp(job.created_at))),
            changesetLink ? el("div", { class: "row-inline" }, changesetLink) : null,
            job.error ? errorNotice(new Error(job.error)) : null,
          );
        }),
      );
      if (jobs.some((j) => j.state === "queued" || j.state === "running") && jobsHost.isConnected) {
        refreshTimer = setTimeout(loadJobs, 2500);
      }
    } catch (err) {
      setChildren(jobsHost, errorNotice(err));
    }
  };

  // Optional file capture upload
  const fileInput = el("input", { type: "file", multiple: true });
  const captureMsg = el("div");
  const uploadBtn = el("button", { type: "button", class: "small primary" }, "Queue File Capture");
  uploadBtn.addEventListener("click", () =>
    busy(uploadBtn, captureMsg, async () => {
      const files = [...fileInput.files];
      if (!files.length) throw new Error("Choose one or more files first.");
      for (const f of files) {
        if (f.size > MAX_FILE_BYTES) throw new Error(`${f.name} (${formatFileSize(f.size)}) exceeds 25 MiB limit.`);
        const q = new URLSearchParams({ file_name: f.name, source_kind: "web", source_reference: f.name });
        await apiUpload(`/v1/capture/file?${q}`, f);
      }
      fileInput.value = "";
      toast("success", `Queued ${files.length} file(s) for background capture.`);
      loadJobs();
    }),
  );

  loadJobs();

  return [
    exportCard,
    details(
      "Bulk File Capture (.txt, .md, .json, .pdf, .docx, audio)",
      false,
      el("div", { class: "row-inline" }, fileInput, uploadBtn),
      captureMsg,
    ),
    el("div", { class: "section-head" }, el("h3", null, "Capture Jobs")),
    jobsHost,
  ];
}

// ---------------------------------------------------------------------------
// Sub-tab 5: General & Revision History

async function generalTab(overview, route) {
  const settings = overview.settings;
  const ownerNames = listEditor(settings.owner_names || [], "Your name or alias", "Add name");
  const namesMsg = el("div");
  const saveNamesBtn = el("button", { type: "submit", class: "small primary" }, "Save Names");

  const assistantText = el("textarea", { value: (settings.instructions && settings.instructions.assistant) || "", placeholder: "Optional instructions appended to the built-in Assistant prompt." });
  const captureText = el("textarea", { value: (settings.instructions && settings.instructions.capture) || "", placeholder: "Optional instructions appended to the built-in Capture prompt." });
  const instMsg = el("div");
  const saveInst = (task, input) => {
    const t = input.value.trim();
    return administer(t ? { action: "set_instructions", task, text: t } : { action: "set_instructions", task });
  };

  const captureSettings = settings.capture || {};
  const maxPartInput = el("input", { type: "number", min: 100, value: String(captureSettings.max_part_chars || 12000), required: true });
  const maxPartsInput = el("input", { type: "number", min: 1, value: String(captureSettings.max_parts || 40), required: true });
  const capMsg = el("div");
  const capSave = el("button", { type: "submit", class: "small primary" }, "Save Capture Settings");

  const history = await api("GET", `/v1/admin/history?limit=15&offset=${offsetFrom(route, "history_offset")}`);

  return [
    el(
      "form",
      {
        class: "card stack",
        onsubmit: (e) => {
          e.preventDefault();
          busy(saveNamesBtn, namesMsg, () => administer({ action: "set_owner_names", names: ownerNames.values() }));
        },
      },
      el("h3", null, "Owner Names"),
      el("p", { class: "hint m-0" }, "Names you go by in notes and transcripts so capture attributes your statements as stated-by-owner."),
      ownerNames.element,
      namesMsg,
      el("div", { class: "actions" }, saveNamesBtn),
    ),
    el(
      "section",
      { class: "card stack" },
      el("h3", null, "Custom Model Instructions"),
      labelled("Assistant instructions", assistantText),
      el(
        "div",
        { class: "actions" },
        el("button", { type: "button", class: "small primary", onclick: (e) => busy(e.target, instMsg, () => saveInst("assistant", assistantText)) }, "Save Assistant"),
        el("button", { type: "button", class: "small", onclick: (e) => busy(e.target, instMsg, () => administer({ action: "set_instructions", task: "assistant" })) }, "Clear"),
      ),
      labelled("Capture instructions", captureText),
      el(
        "div",
        { class: "actions" },
        el("button", { type: "button", class: "small primary", onclick: (e) => busy(e.target, instMsg, () => saveInst("capture", captureText)) }, "Save Capture"),
        el("button", { type: "button", class: "small", onclick: (e) => busy(e.target, instMsg, () => administer({ action: "set_instructions", task: "capture" })) }, "Clear"),
      ),
      instMsg,
    ),
    el(
      "form",
      {
        class: "card stack",
        onsubmit: (e) => {
          e.preventDefault();
          busy(capSave, capMsg, () =>
            administer({
              action: "update_capture",
              settings: {
                ...captureSettings,
                max_part_chars: Number(maxPartInput.value),
                max_parts: Number(maxPartsInput.value),
              },
            }),
          );
        },
      },
      el("h3", null, "Capture Settings"),
      el("div", { class: "row" }, labelled("Max part characters", maxPartInput), labelled("Max parts per source", maxPartsInput)),
      capMsg,
      el("div", { class: "actions" }, capSave),
    ),
    el(
      "section",
      { class: "card stack-sm" },
      el("h3", null, `Configuration Revision History (now #${overview.revision.revision})`),
      el(
        "ol",
        { class: "history-list" },
        (history.revisions || []).map((rev) =>
          el("li", null, el("strong", null, `#${rev.revision} `), rev.summary, el("div", { class: "hint" }, formatTimestamp(rev.created_at))),
        ),
      ),
      pager(history.page, (history.revisions || []).length, "history_offset"),
    ),
  ];
}

// ---------------------------------------------------------------------------
// Settings View Entry Point

export async function settingsView(route) {
  const tab = SETTINGS_TABS.some(([id]) => id === route.segments[0]) ? route.segments[0] : "models";
  const tabs = el(
    "nav",
    { class: "tabs", "aria-label": "Settings sections" },
    SETTINGS_TABS.map(([id, label]) =>
      el("a", { href: `#/settings/${id}`, "aria-current": id === tab ? "page" : null }, label),
    ),
  );

  const overview = await api("GET", "/v1/admin");
  let body;
  if (tab === "models") body = modelsTab(overview);
  else if (tab === "notifications") body = await notificationsTab(overview);
  else if (tab === "types") body = typesTab(overview);
  else if (tab === "export") body = await exportTab();
  else body = await generalTab(overview, route);

  return el(
    "div",
    { class: "stack" },
    viewHeader("Settings", `Configure providers, explicit routes, notifications, entry types, and exports (rev #${overview.revision.revision}).`),
    overview.problems && overview.problems.length
      ? notice("warning", "Startup configuration warnings: ", overview.problems.join("; "))
      : null,
    tabs,
    ...body,
  );
}
