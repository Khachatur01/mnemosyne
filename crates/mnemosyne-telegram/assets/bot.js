// Mnemosyne Telegram bot: the management page, over the bot's own JSON API at
// `/api/v1/*`. Chat labels, usernames and error messages come from elsewhere, so
// all text is added as text nodes or through `element()`; nothing is assigned
// to `innerHTML`.
"use strict";

// The main web UI keeps its token under "mnemosyne.token"; this page is served
// from its own origin, so it uses its own key.
const TOKEN_KEY = "mnemosyne.telegram.token";
// How the bot's settings may be set (the bot's limits).
const CONVERSATION_TURNS = { min: 2, max: 60 };
const IDLE_HOURS = { min: 1, max: 168 };
// How often the chat list is checked while a pairing code is showing.
const PAIRING_POLL_MILLISECONDS = 5000;
// Telegram usernames: 5-32 letters, digits and underscores.
const TELEGRAM_USERNAME = /^[A-Za-z0-9_]{5,32}$/;
// Model provider names: 1-32 lowercase letters, digits and "-".
const PROVIDER_NAME = /^[a-z0-9-]{1,32}$/;
const REASONING_EFFORTS = ["low", "medium", "high", "max"];
// How long a provider waits for an answer unless told otherwise.
const DEFAULT_TIMEOUT_SECONDS = 120;

const state = {
  token: null,
  flash: null,
  status: null,
  statusError: null,
  chats: null,
  chatsError: null,
  settings: null,
  settingsError: null,
  // `GET /model`: adapters, providers, routes and which assistant answers.
  model: null,
  modelError: null,
  // `GET /instructions`: the bot's own, the server's and the built-in prompt.
  instructions: null,
  instructionsError: null,
  // Provider name -> promise of the models it offers, asked once per paint.
  providerModelLists: new Map(),
  // `{ code, expiresAt, botUsername, knownChatIds, linked, expired }` while a code is in play.
  pairing: null,
  pairingTimers: [],
  replacingToken: false,
  cards: null,
};

// ---------------------------------------------------------------------------
// Storage

function readStoredToken() {
  try {
    return sessionStorage.getItem(TOKEN_KEY) || localStorage.getItem(TOKEN_KEY);
  } catch {
    return null;
  }
}

function storeToken(token, keepSignedIn) {
  try {
    sessionStorage.setItem(TOKEN_KEY, token);
    if (keepSignedIn) {
      localStorage.setItem(TOKEN_KEY, token);
    } else {
      localStorage.removeItem(TOKEN_KEY);
    }
  } catch {
    // Storage may be unavailable (private mode); the session lasts until reload.
  }
}

function forgetToken() {
  try {
    sessionStorage.removeItem(TOKEN_KEY);
    localStorage.removeItem(TOKEN_KEY);
  } catch {
    // Nothing stored.
  }
}

// ---------------------------------------------------------------------------
// DOM

const PROPERTY_ATTRIBUTES = new Set(["value", "checked", "disabled", "required", "hidden", "autofocus", "readOnly"]);

/** Builds an element; string children become text nodes. */
function element(tag, attributes, ...children) {
  const node = document.createElement(tag);
  for (const [name, value] of Object.entries(attributes || {})) {
    if (value === undefined || value === null || value === false) {
      continue;
    }
    if (name.startsWith("on") && typeof value === "function") {
      node.addEventListener(name.slice(2), value);
    } else if (name === "class") {
      node.className = value;
    } else if (PROPERTY_ATTRIBUTES.has(name)) {
      node[name] = value;
    } else {
      node.setAttribute(name, value === true ? "" : String(value));
    }
  }
  appendChildren(node, children);
  return node;
}

function appendChildren(parent, children) {
  for (const child of children.flat(Infinity)) {
    if (child === null || child === undefined || child === false) {
      continue;
    }
    parent.append(child instanceof Node ? child : String(child));
  }
}

function badge(text, tone) {
  return element("span", { class: tone ? `badge ${tone}` : "badge" }, text);
}

function notice(tone, ...children) {
  return element("div", { class: `notice ${tone}`, role: tone === "error" ? "alert" : "status" }, ...children);
}

function spinnerNotice(text) {
  return notice("info", element("span", { class: "spinner", "aria-hidden": "true" }), text);
}

function emptyState(text) {
  return element("p", { class: "empty" }, text);
}

function labelled(labelText, control, hint) {
  return element("label", null, labelText, hint ? element("span", { class: "hint" }, hint) : null, control);
}

function select(choices, selectedValue, attributes) {
  return element(
    "select",
    attributes,
    choices.map(([value, text]) => element("option", { value, selected: value === selectedValue }, text)),
  );
}

function checkbox(labelText, checked) {
  const input = element("input", { type: "checkbox", checked });
  return { input, label: element("label", { class: "check" }, input, labelText) };
}

/** A card with a heading, an optional action beside it, and a body to paint. */
function card(title, headerAction) {
  const body = element("div", { class: "stack" });
  const node = element(
    "section",
    { class: "card stack" },
    element("div", { class: "card-header" }, element("h3", null, title), headerAction || null),
    body,
  );
  return { node, body };
}

/** A button that is disabled with its reason beside it while `reason()` gives one. */
function guardedButton(button, reason) {
  const why = element("span", { class: "hint" });
  const sync = () => {
    const text = reason();
    button.disabled = Boolean(text);
    button.title = text || "";
    why.textContent = text || "";
  };
  sync();
  return { element: element("span", { class: "row-inline" }, button, why), sync };
}

/** Runs `action` with `button` disabled, showing errors in `messageArea`. */
async function busy(button, messageArea, action) {
  button.disabled = true;
  if (messageArea) {
    messageArea.replaceChildren();
  }
  try {
    await action();
  } catch (error) {
    if (isSignedOutError(error)) {
      return;
    }
    if (messageArea) {
      messageArea.replaceChildren(errorNotice(error));
    }
  } finally {
    button.disabled = false;
  }
}

function formatTimestamp(isoTimestamp) {
  const date = new Date(isoTimestamp);
  if (Number.isNaN(date.getTime())) {
    return isoTimestamp;
  }
  return date.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
}

/** "14:59" for 899 seconds. */
function formatCountdown(seconds) {
  const whole = Math.max(0, Math.ceil(seconds));
  const minutes = Math.floor(whole / 60);
  const rest = String(whole % 60).padStart(2, "0");
  return `${minutes}:${rest}`;
}

/** `@name`, a link to the bot in Telegram when the name looks like a Telegram username. */
function botLink(username) {
  if (!username) {
    return null;
  }
  if (!TELEGRAM_USERNAME.test(username)) {
    return element("span", null, `@${username}`);
  }
  return element(
    "a",
    { href: `https://t.me/${username}`, target: "_blank", rel: "noopener noreferrer" },
    `@${username}`,
  );
}

// ---------------------------------------------------------------------------
// API

class ApiError extends Error {
  constructor(status, message) {
    super(message);
    this.status = status;
  }
}

/** Thrown after a 401 has sent the page back to the sign-in form. */
class SignedOutError extends ApiError {}

function isSignedOutError(error) {
  return error instanceof SignedOutError;
}

async function api(method, path, body) {
  const headers = { Accept: "application/json" };
  if (state.token) {
    headers.Authorization = `Bearer ${state.token}`;
  }
  const init = { method, headers, cache: "no-store", credentials: "omit" };
  if (body !== undefined) {
    headers["Content-Type"] = "application/json";
    init.body = JSON.stringify(body);
  }
  let response;
  try {
    response = await fetch(`/api/v1${path}`, init);
  } catch {
    throw new ApiError(0, "Cannot reach the bot.");
  }
  const text = await response.text();
  let data = null;
  if (text) {
    try {
      data = JSON.parse(text);
    } catch {
      data = null;
    }
  }
  if (!response.ok) {
    const message = (data && typeof data.error === "string" && data.error) || `Request failed with HTTP ${response.status}.`;
    if (response.status === 401 && state.cards) {
      signOut(message);
      throw new SignedOutError(401, message);
    }
    throw new ApiError(response.status, message);
  }
  return data;
}

function describeError(error) {
  return String(error && error.message ? error.message : error);
}

function errorNotice(error) {
  return notice("error", describeError(error));
}

// ---------------------------------------------------------------------------
// Session

function signOut(message) {
  stopPairingTimers();
  forgetToken();
  Object.assign(state, {
    token: null,
    status: null,
    statusError: null,
    chats: null,
    chatsError: null,
    settings: null,
    settingsError: null,
    model: null,
    modelError: null,
    instructions: null,
    instructionsError: null,
    pairing: null,
    replacingToken: false,
    cards: null,
  });
  if (message) {
    state.flash = { tone: "warning", message };
  }
  render();
}

function takeFlash() {
  const flash = state.flash;
  state.flash = null;
  return flash ? notice(flash.tone, flash.message) : null;
}

function signInView() {
  const tokenInput = element("input", {
    type: "password",
    name: "token",
    autocomplete: "off",
    spellcheck: "false",
    required: true,
    autofocus: true,
    placeholder: "Paste the owner token",
  });
  const keep = checkbox("Keep me signed in on this device", false);
  const messageArea = element("div");
  const submit = element("button", { type: "submit", class: "primary" }, "Sign in");
  const form = element(
    "form",
    {
      class: "card stack",
      onsubmit: (event) => {
        event.preventDefault();
        busy(submit, messageArea, async () => {
          const token = tokenInput.value.trim();
          if (!token) {
            throw new Error("Paste the owner token.");
          }
          state.token = token;
          let status;
          try {
            status = await api("GET", "/status");
          } catch (error) {
            state.token = null;
            if (error instanceof ApiError && error.status === 401) {
              throw new Error(`That token was not accepted: ${error.message}`);
            }
            throw error;
          }
          storeToken(token, keep.input.checked);
          state.status = status;
          render();
        });
      },
    },
    labelled(
      "Owner token",
      tokenInput,
      "The Mnemosyne owner token, the same as for the main app (admin.token in the server's state directory). The bot checks it with the server; the first sign-in also connects the bot to the server.",
    ),
    keep.label,
    element("div", { class: "actions" }, submit),
    messageArea,
  );
  return element(
    "main",
    null,
    element("div", { class: "signin" }, element("h1", null, "Mnemosyne Telegram bot"), takeFlash(), form),
  );
}

// ---------------------------------------------------------------------------
// Loading

async function loadStatus() {
  try {
    state.status = await api("GET", "/status");
    state.statusError = null;
  } catch (error) {
    if (isSignedOutError(error)) {
      throw error;
    }
    state.statusError = error;
  }
}

async function loadChats() {
  try {
    const response = await api("GET", "/chats");
    state.chats = (response && Array.isArray(response.chats)) ? response.chats : [];
    state.chatsError = null;
  } catch (error) {
    if (isSignedOutError(error)) {
      throw error;
    }
    state.chatsError = error;
  }
}

async function loadSettings() {
  try {
    state.settings = await api("GET", "/settings");
    state.settingsError = null;
  } catch (error) {
    if (isSignedOutError(error)) {
      throw error;
    }
    state.settingsError = error;
  }
}

async function loadModel() {
  try {
    state.model = await api("GET", "/model");
    state.modelError = null;
  } catch (error) {
    if (isSignedOutError(error)) {
      throw error;
    }
    state.modelError = error;
  }
}

async function loadInstructions() {
  try {
    state.instructions = await api("GET", "/instructions");
    state.instructionsError = null;
  } catch (error) {
    if (isSignedOutError(error)) {
      throw error;
    }
    state.instructionsError = error;
  }
}

/** Fetches the status and the chat list again and repaints what depends on them. */
async function refreshStatusAndChats() {
  await Promise.all([loadStatus(), loadChats()]);
  paintStatusDependents();
}

function paintStatusDependents() {
  if (!state.cards) {
    return;
  }
  paintStatus();
  paintToken();
  paintChats();
  paintAttention();
}

// ---------------------------------------------------------------------------
// Dashboard

function dashboardView() {
  const header = element(
    "header",
    { class: "topbar" },
    element("h1", { class: "brand" }, "Mnemosyne Telegram bot"),
    element("button", { type: "button", class: "small", onclick: () => signOut() }, "Sign out"),
  );

  const refreshButton = element("button", { type: "button", class: "small" }, "Refresh");
  refreshButton.addEventListener("click", () => {
    busy(refreshButton, null, refreshStatusAndChats);
  });

  state.cards = {
    status: card("Status", refreshButton),
    token: card("Bot token"),
    chats: card("Chats"),
    settings: card("Conversation"),
    model: card("Model"),
    instructions: card("Instructions"),
    attention: card("Attention & Triggers"),
    tokenKey: null,
  };
  const cards = state.cards;
  for (const name of ["status", "token", "chats", "settings", "model", "instructions", "attention"]) {
    cards[name].body.replaceChildren(spinnerNotice("Loading…"));
  }

  const content = element(
    "main",
    null,
    takeFlash(),
    cards.status.node,
    cards.token.node,
    cards.chats.node,
    cards.settings.node,
    cards.model.node,
    cards.instructions.node,
    cards.attention.node,
  );

  Promise.all([state.status ? Promise.resolve() : loadStatus(), loadChats(), loadSettings(), loadModel(), loadInstructions()])
    .then(() => {
      paintStatusDependents();
      paintSettings();
      paintModel();
      paintInstructions();
    })
    .catch(() => {
      // A 401 has already gone back to the sign-in form.
    });

  return [header, content];
}

// Status ---------------------------------------------------------------------

function paintStatus() {
  const body = state.cards.status.body;
  const status = state.status;
  if (!status) {
    body.replaceChildren(state.statusError ? errorNotice(state.statusError) : spinnerNotice("Loading…"));
    return;
  }
  const server = status.server || {};
  const telegram = status.telegram || {};

  const serverState = server.connected
    ? badge("connected", "success")
    : badge(server.error ? "error" : "not connected", "danger");
  const telegramState = telegram.error
    ? badge("error", "danger")
    : telegram.token_set
      ? badge("token set", "success")
      : badge("no token", "warning");

  body.replaceChildren(
    state.statusError ? notice("warning", `Could not refresh: ${describeError(state.statusError)}`) : null,
    element(
      "dl",
      { class: "fields" },
      element("dt", null, "Server"),
      element("dd", null, serverState, server.url ? element("code", null, server.url) : null),
      element("dt", null, "Telegram"),
      element("dd", null, telegramState, botLink(telegram.bot_username)),
      element("dt", null, "Linked chats"),
      element("dd", null, String(Number(status.linked_chats) || 0)),
      status.assistant ? element("dt", null, "Assistant") : null,
      status.assistant ? element("dd", null, assistantDescription(status.assistant)) : null,
    ),
    server.error ? notice("error", `Server: ${server.error}`) : null,
    telegram.error ? notice("error", `Telegram: ${telegram.error}`) : null,
  );
}

/** "your model provider/model" or "the server's". */
function assistantDescription(assistant) {
  if (assistant.uses === "own") {
    return [element("span", null, "your model"), assistant.model ? element("code", null, assistant.model) : null];
  }
  return element("span", null, "the server's");
}

// Bot token ------------------------------------------------------------------

function telegramStatus() {
  return (state.status && state.status.telegram) || {};
}

function paintToken() {
  const cards = state.cards;
  const telegram = telegramStatus();
  // Repaint only when what the card shows changes, so typing is not lost.
  const key = JSON.stringify([Boolean(state.status), telegram.token_set, telegram.bot_username, telegram.error, state.replacingToken]);
  if (cards.tokenKey === key) {
    return;
  }
  cards.tokenKey = key;
  const body = cards.token.body;
  if (!state.status) {
    body.replaceChildren(state.statusError ? errorNotice(state.statusError) : spinnerNotice("Loading…"));
    return;
  }
  if (telegram.token_set && !state.replacingToken) {
    body.replaceChildren(...tokenSetView(telegram));
  } else {
    body.replaceChildren(tokenForm(Boolean(telegram.token_set)));
  }
}

function tokenSetView(telegram) {
  const messageArea = element("div");
  const replace = element(
    "button",
    {
      type: "button",
      onclick: () => {
        state.replacingToken = true;
        paintToken();
      },
    },
    "Replace",
  );
  const remove = element("button", { type: "button", class: "danger" }, "Remove");
  remove.addEventListener("click", () => {
    if (!confirm("Remove the bot token? The bot stops answering in Telegram until a token is set again.")) {
      return;
    }
    busy(remove, messageArea, async () => {
      await api("DELETE", "/telegram/token");
      state.replacingToken = false;
      await refreshStatusAndChats();
    });
  });
  return [
    element(
      "p",
      { class: "row-inline" },
      element("span", null, "The bot answers as "),
      botLink(telegram.bot_username) || element("span", null, "(name not known yet)"),
    ),
    telegram.error ? notice("error", telegram.error) : null,
    element("p", { class: "hint" }, "Removing the token stops the bot: it answers no one until a token is set again."),
    element("div", { class: "actions" }, replace, remove),
    messageArea,
  ];
}

function tokenForm(replacing) {
  const input = element("input", {
    type: "password",
    autocomplete: "off",
    spellcheck: "false",
    required: true,
    placeholder: "123456789:AA…",
  });
  const messageArea = element("div");
  const save = element("button", { type: "submit", class: "primary" }, "Save");
  const guard = guardedButton(save, () => (input.value.trim() ? "" : "Paste the token first."));
  input.addEventListener("input", guard.sync);
  const cancel = replacing
    ? element(
        "button",
        {
          type: "button",
          onclick: () => {
            state.replacingToken = false;
            paintToken();
          },
        },
        "Cancel",
      )
    : null;
  return element(
    "form",
    {
      class: "stack",
      onsubmit: (event) => {
        event.preventDefault();
        const token = input.value.trim();
        if (!token) {
          return;
        }
        busy(save, messageArea, async () => {
          state.status = await api("PUT", "/telegram/token", { token });
          state.statusError = null;
          state.replacingToken = false;
          await loadChats();
          paintStatusDependents();
        }).finally(guard.sync);
      },
    },
    labelled(
      replacing ? "New bot token" : "Bot token",
      input,
      "Get it from @BotFather in Telegram (/newbot, or /token for an existing bot). Telegram checks it when you save.",
    ),
    element("div", { class: "actions" }, guard.element, cancel),
    messageArea,
  );
}

// Chats ----------------------------------------------------------------------

function chatName(chat) {
  return chat.label ? chat.label : `Chat ${chat.chat_id}`;
}

function paintChats() {
  const body = state.cards.chats.body;
  const telegram = telegramStatus();
  const pairing = state.pairing;
  if (pairing && !pairing.linked && !pairing.expired && state.chats) {
    // A refresh may show the new chat before the next poll does.
    const newChat = state.chats.find((chat) => !pairing.knownChatIds.has(String(chat.chat_id)));
    if (newChat) {
      pairing.linked = newChat;
      stopPairingTimers();
    }
  }

  const messageArea = element("div");
  const pair = element("button", { type: "button", class: "primary" }, "Pair a chat");
  const pairGuard = guardedButton(pair, () => {
    if (!state.status) {
      return "The bot's status is not known yet.";
    }
    if (!telegram.token_set) {
      return "Set the bot token first: without it no chat can reach the bot.";
    }
    return "";
  });
  pair.addEventListener("click", () => {
    busy(pair, messageArea, startPairing).finally(pairGuard.sync);
  });

  body.replaceChildren(
    element(
      "p",
      { class: "hint" },
      "Chats linked to the bot can talk to your memory and receive trigger notifications. Linking needs a one-time code sent from the chat.",
    ),
    chatList(),
    pairingPanel(),
    element("div", { class: "actions" }, pairGuard.element),
    messageArea,
  );
}

function chatList() {
  if (state.chats === null) {
    return state.chatsError ? errorNotice(state.chatsError) : spinnerNotice("Loading chats…");
  }
  const warning = state.chatsError ? notice("warning", `Could not refresh: ${describeError(state.chatsError)}`) : null;
  if (state.chats.length === 0) {
    return element("div", null, warning, emptyState("No chat is linked yet."));
  }
  return element(
    "div",
    null,
    warning,
    element(
      "ul",
      { class: "plain" },
      state.chats.map((chat) => chatItem(chat)),
    ),
  );
}

function chatItem(chat) {
  const messageArea = element("div");
  const unlink = element("button", { type: "button", class: "small danger" }, "Unlink");
  unlink.addEventListener("click", () => {
    if (!confirm(`Unlink ${chatName(chat)}? It can no longer use the bot or receive notifications until it is paired again.`)) {
      return;
    }
    busy(unlink, messageArea, async () => {
      try {
        await api("DELETE", `/chats/${encodeURIComponent(String(chat.chat_id))}`);
      } catch (error) {
        // Already gone: the list was out of date.
        if (!(error instanceof ApiError && error.status === 404)) {
          throw error;
        }
      }
      await refreshStatusAndChats();
    });
  });
  return element(
    "li",
    null,
    element(
      "div",
      { class: "row-inline" },
      element(
        "span",
        { class: "grow" },
        element("strong", null, chatName(chat)),
        " ",
        element(
          "span",
          { class: "meta" },
          chat.label ? `(${chat.chat_id}) ` : "",
          chat.linked_at ? `linked ${formatTimestamp(chat.linked_at)}` : "",
        ),
      ),
      unlink,
    ),
    messageArea,
  );
}

// Pairing --------------------------------------------------------------------

function stopPairingTimers() {
  for (const timer of state.pairingTimers) {
    clearInterval(timer);
  }
  state.pairingTimers = [];
}

async function startPairing() {
  stopPairingTimers();
  const response = await api("POST", "/pairing-codes");
  const expiresAt = new Date(response.expires_at);
  state.pairing = {
    code: String(response.code),
    expiresAt: Number.isNaN(expiresAt.getTime()) ? new Date(Date.now() + 15 * 60 * 1000) : expiresAt,
    botUsername: response.bot_username || telegramStatus().bot_username || null,
    knownChatIds: new Set((state.chats || []).map((chat) => String(chat.chat_id))),
    linked: null,
    expired: false,
  };
  state.pairingTimers.push(setInterval(tickPairing, 1000));
  state.pairingTimers.push(setInterval(pollForNewChat, PAIRING_POLL_MILLISECONDS));
  paintChats();
}

function pairingSecondsLeft() {
  return (state.pairing.expiresAt.getTime() - Date.now()) / 1000;
}

function tickPairing() {
  const pairing = state.pairing;
  if (!pairing || pairing.linked || pairing.expired) {
    stopPairingTimers();
    return;
  }
  if (pairingSecondsLeft() <= 0) {
    pairing.expired = true;
    stopPairingTimers();
    paintChats();
    return;
  }
  const countdown = document.getElementById("pairing-countdown");
  if (countdown) {
    countdown.textContent = formatCountdown(pairingSecondsLeft());
  }
}

async function pollForNewChat() {
  const pairing = state.pairing;
  if (!pairing || pairing.linked || pairing.expired) {
    return;
  }
  let response;
  try {
    response = await api("GET", "/chats");
  } catch {
    // A 401 has signed out; anything else is retried on the next tick.
    return;
  }
  if (state.pairing !== pairing) {
    return;
  }
  const chats = (response && Array.isArray(response.chats)) ? response.chats : [];
  state.chats = chats;
  state.chatsError = null;
  const newChat = chats.find((chat) => !pairing.knownChatIds.has(String(chat.chat_id)));
  if (newChat) {
    pairing.linked = newChat;
    stopPairingTimers();
    await loadStatus().catch(() => {});
    paintStatusDependents();
  }
}

async function copyText(text, feedback) {
  try {
    await navigator.clipboard.writeText(text);
    feedback.textContent = "Copied.";
  } catch {
    feedback.textContent = "Copying is not available here: select the code and copy it.";
  }
}

function pairingPanel() {
  const pairing = state.pairing;
  if (!pairing) {
    return null;
  }
  const dismiss = element(
    "button",
    {
      type: "button",
      class: "small",
      onclick: () => {
        stopPairingTimers();
        state.pairing = null;
        paintChats();
      },
    },
    "Dismiss",
  );
  if (pairing.linked) {
    return notice(
      "success",
      element("div", { class: "row-inline" }, element("span", { class: "grow" }, `Linked: ${chatName(pairing.linked)}.`), dismiss),
    );
  }
  if (pairing.expired) {
    return notice(
      "warning",
      element(
        "div",
        { class: "row-inline" },
        element("span", { class: "grow" }, "The pairing code expired before a chat used it. Pair again for a new code."),
        dismiss,
      ),
    );
  }
  const command = `/link ${pairing.code}`;
  const feedback = element("span", { class: "hint", "aria-live": "polite" });
  const copy = element("button", { type: "button", class: "small", onclick: () => copyText(command, feedback) }, "Copy command");
  return element(
    "div",
    { class: "pairing" },
    element("div", { class: "pairing-code", "aria-label": "Pairing code" }, pairing.code),
    element(
      "p",
      null,
      "Send ",
      element("code", null, command),
      " to ",
      botLink(pairing.botUsername) || element("span", null, "the bot"),
      " in a private chat.",
    ),
    element(
      "p",
      { class: "hint" },
      "The code links one chat, once. It expires in ",
      element("span", { id: "pairing-countdown", class: "countdown" }, formatCountdown(pairingSecondsLeft())),
      ` (at ${formatTimestamp(pairing.expiresAt.toISOString())}). This list updates when the chat is linked.`,
    ),
    element("div", { class: "actions" }, copy, feedback, dismiss),
  );
}

// Conversation settings ------------------------------------------------------

function paintSettings() {
  const body = state.cards.settings.body;
  if (!state.settings) {
    body.replaceChildren(state.settingsError ? errorNotice(state.settingsError) : spinnerNotice("Loading…"));
    return;
  }
  const saved = state.settings;
  const turns = element("input", {
    type: "number",
    min: CONVERSATION_TURNS.min,
    max: CONVERSATION_TURNS.max,
    step: 1,
    required: true,
    inputmode: "numeric",
    value: String(saved.conversation_turns),
  });
  const idle = element("input", {
    type: "number",
    min: IDLE_HOURS.min,
    max: IDLE_HOURS.max,
    step: 1,
    required: true,
    inputmode: "numeric",
    value: String(saved.idle_hours),
  });
  const messageArea = element("div");
  const save = element("button", { type: "submit", class: "primary" }, "Save");

  const parsed = (input, range) => {
    const text = input.value.trim();
    if (!/^\d+$/.test(text)) {
      return null;
    }
    const value = Number(text);
    return value >= range.min && value <= range.max ? value : null;
  };
  const reason = () => {
    const turnsValue = parsed(turns, CONVERSATION_TURNS);
    const idleValue = parsed(idle, IDLE_HOURS);
    if (turnsValue === null) {
      return `Remembered messages must be a whole number from ${CONVERSATION_TURNS.min} to ${CONVERSATION_TURNS.max}.`;
    }
    if (idleValue === null) {
      return `Idle hours must be a whole number from ${IDLE_HOURS.min} to ${IDLE_HOURS.max}.`;
    }
    if (turnsValue === saved.conversation_turns && idleValue === saved.idle_hours) {
      return "Nothing changed.";
    }
    return "";
  };
  const guard = guardedButton(save, reason);
  turns.addEventListener("input", guard.sync);
  idle.addEventListener("input", guard.sync);

  body.replaceChildren(
    element(
      "form",
      {
        class: "stack",
        onsubmit: (event) => {
          event.preventDefault();
          if (reason()) {
            return;
          }
          const update = {
            conversation_turns: parsed(turns, CONVERSATION_TURNS),
            idle_hours: parsed(idle, IDLE_HOURS),
          };
          busy(save, messageArea, async () => {
            state.settings = await api("PUT", "/settings", update);
            state.settingsError = null;
            paintSettings();
            state.cards.settings.body.append(notice("success", "Saved."));
          }).finally(guard.sync);
        },
      },
      element(
        "p",
        { class: "hint" },
        "The assistant in Telegram keeps a short conversation per chat. Sending /new in a chat starts over at any time.",
      ),
      element(
        "div",
        { class: "row" },
        labelled(
          "Remembered messages",
          turns,
          `How many recent messages the assistant keeps in mind (${CONVERSATION_TURNS.min}–${CONVERSATION_TURNS.max}).`,
        ),
        labelled(
          "Start over after (hours idle)",
          idle,
          `After this many hours without a message, the conversation starts over (${IDLE_HOURS.min}–${IDLE_HOURS.max}).`,
        ),
      ),
      element("div", { class: "actions" }, guard.element),
      messageArea,
    ),
  );
}

// Model ----------------------------------------------------------------------

function adapterById(model, id) {
  return (model.adapters || []).find((adapter) => adapter.id === id);
}

function adapterLabel(model, id) {
  const descriptor = adapterById(model, id);
  return descriptor ? descriptor.label : id;
}

/** Providers whose adapter can answer a conversation. */
function chatProviders(model) {
  return (model.providers || []).filter((provider) => {
    const descriptor = adapterById(model, provider.adapter);
    return descriptor && descriptor.serves_chat;
  });
}

/** A whole number of at least 1 from `text`, or null. */
function positiveWhole(text) {
  const trimmed = text.trim();
  if (!/^\d+$/.test(trimmed)) {
    return null;
  }
  const value = Number(trimmed);
  return value >= 1 && Number.isSafeInteger(value) ? value : null;
}

/** The models a provider offers, asked of it once per paint of the card. */
function providerModels(name) {
  const lists = state.providerModelLists;
  if (!lists.has(name)) {
    const listing = api("GET", `/model/providers/${encodeURIComponent(name)}/models`).then((reply) =>
      reply && Array.isArray(reply.models) ? reply.models.map(String) : [],
    );
    // A failed listing is asked again next time.
    listing.catch(() => lists.delete(name));
    lists.set(name, listing);
  }
  return lists.get(name);
}

/** Stores a new model object, refreshes the status's assistant line and repaints. */
async function modelChanged(model, message) {
  state.model = model;
  state.modelError = null;
  await loadStatus();
  paintStatus();
  paintModel(message);
  // Which instructions apply follows which assistant answers.
  paintInstructions();
}

async function reloadModel(message) {
  await loadModel();
  await loadStatus();
  paintStatus();
  paintModel(message);
  paintInstructions();
}

function paintModel(message) {
  const body = state.cards.model.body;
  const model = state.model;
  if (!model) {
    body.replaceChildren(state.modelError ? errorNotice(state.modelError) : spinnerNotice("Loading…"));
    return;
  }
  // Providers may have changed: ask them for their models again.
  state.providerModelLists.clear();
  body.replaceChildren(
    ...modelIntro(model),
    state.modelError ? notice("warning", `Could not refresh: ${describeError(state.modelError)}`) : null,
    message ? notice("success", message) : null,
    element("h4", null, "Providers"),
    providerList(model),
    addProviderSection(model),
    element("h4", null, "Models"),
    routesEditor(model),
  );
}

function modelIntro(model) {
  const first = model.routes && model.routes.length ? model.routes[0] : null;
  const current =
    model.uses === "own" && first
      ? element(
          "p",
          { class: "row-inline" },
          badge("own model", "success"),
          element("span", null, "The bot answers with "),
          element("code", null, `${first.provider} · ${first.model}`),
          model.routes.length > 1 ? element("span", { class: "meta" }, `(+${model.routes.length - 1} fallback${model.routes.length > 2 ? "s" : ""})`) : null,
        )
      : element(
          "p",
          { class: "row-inline" },
          badge("server's assistant"),
          element("span", null, "No model is set here: the bot uses the Mnemosyne server's assistant."),
        );
  return [
    current,
    element(
      "p",
      { class: "hint" },
      "The bot can run the assistant itself with a model of your choice; without one it uses the server's assistant. "
        + "The model must support tool calling: Claude does; for llama.cpp, run ",
      element("code", null, "llama-server --jinja"),
      ".",
    ),
    notice(
      "warning",
      "Everything you say to the bot, and what it reads from your vault to answer, goes to the provider of the model that answers.",
    ),
  ];
}

// Providers ------------------------------------------------------------------

function providerList(model) {
  const providers = model.providers || [];
  if (!providers.length) {
    return emptyState("No provider yet. Add one below: a local OpenAI-style server (llama.cpp, Ollama) or a hosted API such as Claude.");
  }
  return element(
    "ul",
    { class: "plain" },
    providers.map((provider) => providerItem(model, provider)),
  );
}

function providerItem(model, provider) {
  const descriptor = adapterById(model, provider.adapter);
  const routed = (model.routes || []).some((route) => route.provider === provider.name);
  const messageArea = element("div");
  const remove = element("button", { type: "button", class: "small danger" }, "Remove");
  const guard = guardedButton(remove, () =>
    routed ? "A model in the list below uses it: remove that model and save first." : "",
  );
  remove.addEventListener("click", () => {
    if (!confirm(`Remove provider “${provider.name}” and its stored API key?`)) {
      return;
    }
    busy(remove, messageArea, async () => {
      try {
        await api("DELETE", `/model/providers/${encodeURIComponent(provider.name)}`);
      } catch (error) {
        // Already gone: the list was out of date.
        if (!(error instanceof ApiError && error.status === 404)) {
          throw error;
        }
      }
      await reloadModel(`Removed provider “${provider.name}”.`);
    }).finally(guard.sync);
  });

  let timeoutText = null;
  if (!descriptor || descriptor.networked) {
    timeoutText = provider.timeout_seconds === null || provider.timeout_seconds === undefined
      ? "waits as long as the model needs"
      : `gives up after ${provider.timeout_seconds} s`;
  }
  return element(
    "li",
    { class: "stack" },
    element(
      "div",
      { class: "row-inline" },
      element(
        "span",
        { class: "grow row-inline" },
        element("strong", null, provider.name),
        badge(adapterLabel(model, provider.adapter)),
        provider.has_api_key ? badge("API key stored", "success") : null,
        routed ? badge("in use") : null,
      ),
      guard.element,
    ),
    element(
      "div",
      { class: "meta row-inline" },
      provider.base_url ? element("code", null, provider.base_url) : null,
      timeoutText ? element("span", null, timeoutText) : null,
    ),
    messageArea,
    element("details", { class: "editor" }, element("summary", null, "Edit"), providerForm(model, provider)),
  );
}

function addProviderSection(model) {
  if (!(model.adapters || []).length) {
    return notice("warning", "The bot offers no model adapters, so no provider can be added.");
  }
  return element(
    "details",
    { class: "editor", open: !(model.providers || []).length },
    element("summary", null, "Add provider"),
    providerForm(model, null),
  );
}

/** A provider form whose fields follow the chosen adapter's description. */
function providerForm(model, provider) {
  const editing = Boolean(provider);
  const stored = editing && Boolean(provider.has_api_key);
  const adapters = model.adapters || [];

  const nameInput = element("input", {
    type: "text",
    value: editing ? provider.name : "",
    readOnly: editing,
    required: true,
    maxlength: 32,
    autocomplete: "off",
    spellcheck: "false",
    placeholder: "claude",
  });
  const adapterSelect = select(
    adapters.map((descriptor) => [descriptor.id, descriptor.label]),
    editing && adapterById(model, provider.adapter) ? provider.adapter : adapters[0].id,
  );
  const adapterHint = element("span", { class: "hint" });

  const baseUrl = element("input", {
    type: "url",
    value: editing && provider.base_url ? provider.base_url : "",
    autocomplete: "off",
    spellcheck: "false",
  });
  const baseUrlHint = element("span", { class: "hint" });
  const baseUrlLabel = element("label", null, "Base URL", baseUrlHint, baseUrl);

  const keyChoice = stored
    ? select(
        [
          ["keep", "Keep the stored key"],
          ["replace", "Replace it"],
          ["clear", "Remove it"],
        ],
        "keep",
      )
    : null;
  const keyInput = element("input", {
    type: "password",
    autocomplete: "new-password",
    spellcheck: "false",
  });
  const keyHint = element("span", { class: "hint" });
  const keyInputLabel = element("label", null, stored ? "New API key" : "API key", keyHint, keyInput);
  const keyField = element(
    "div",
    { class: "stack" },
    keyChoice ? labelled("API key", keyChoice, "A key is stored; it is never shown again.") : null,
    keyInputLabel,
  );

  const unlimitedNow = editing && (provider.timeout_seconds === null || provider.timeout_seconds === undefined);
  const timeout = element("input", {
    type: "number",
    min: 1,
    step: 1,
    inputmode: "numeric",
    value: String(editing && !unlimitedNow ? provider.timeout_seconds : DEFAULT_TIMEOUT_SECONDS),
  });
  const unlimited = checkbox("Wait as long as the model needs (slow local hardware)", unlimitedNow);
  const connection = element(
    "div",
    { class: "stack" },
    labelled("Timeout (seconds)", timeout, "How long to wait for an answer before giving up."),
    unlimited.label,
  );

  const optionsArea = element("div", { class: "stack" });
  let optionBoxes = [];

  const descriptor = () => adapterById(model, adapterSelect.value);
  const keyTyped = () => keyInput.value.trim();

  // Shows only the fields the chosen adapter takes.
  const syncFields = () => {
    const chosen = descriptor();
    adapterHint.textContent = chosen.description || "";
    baseUrlLabel.hidden = chosen.base_url === "unused";
    baseUrl.required = chosen.base_url === "required";
    baseUrl.placeholder = chosen.default_base_url || (chosen.base_url === "required" ? "http://127.0.0.1:8080/v1" : "");
    baseUrlHint.textContent = chosen.base_url === "required"
      ? "Required. Include the /v1 path, as in http://127.0.0.1:8080/v1."
      : chosen.default_base_url
        ? `Optional; empty means ${chosen.default_base_url}.`
        : "Optional.";
    keyField.hidden = chosen.api_key === "unused";
    keyInputLabel.hidden = Boolean(keyChoice) && keyChoice.value !== "replace";
    keyInput.required = !keyInputLabel.hidden && (chosen.api_key === "required" || Boolean(keyChoice));
    keyHint.textContent = `${chosen.api_key === "required" ? "Required." : "Optional."} Kept by the bot and never shown again.`;
    connection.hidden = !chosen.networked;
    timeout.disabled = unlimited.input.checked;
  };
  // A new adapter brings its own options.
  const syncAdapter = () => {
    const chosen = descriptor();
    optionBoxes = (chosen.options || []).map((option) => {
      const current =
        editing && provider.adapter === chosen.id && provider.options && option.key in provider.options
          ? Boolean(provider.options[option.key])
          : Boolean(option.default);
      const box = checkbox(option.label, current);
      box.label.append(element("span", { class: "hint" }, option.description || ""));
      return { key: option.key, ...box };
    });
    optionsArea.replaceChildren(...optionBoxes.map((box) => box.label));
    syncFields();
  };

  const reason = () => {
    const chosen = descriptor();
    const name = nameInput.value.trim();
    if (!editing) {
      if (!PROVIDER_NAME.test(name)) {
        return "Name: 1–32 lowercase letters, digits or “-”.";
      }
      if ((model.providers || []).some((existing) => existing.name === name)) {
        return `A provider named “${name}” exists: edit it instead.`;
      }
    }
    if (chosen.base_url !== "unused") {
      const url = baseUrl.value.trim();
      if (!url && chosen.base_url === "required") {
        return "This adapter needs a base URL.";
      }
      if (url) {
        let parsed = null;
        try {
          parsed = new URL(url);
        } catch {
          parsed = null;
        }
        if (!parsed || (parsed.protocol !== "http:" && parsed.protocol !== "https:")) {
          return "The base URL must be an http:// or https:// address.";
        }
      }
    }
    if (chosen.api_key !== "unused") {
      const choice = keyChoice ? keyChoice.value : "replace";
      if (keyChoice && choice === "replace" && !keyTyped()) {
        return "Type the new API key, or keep the stored one.";
      }
      if (chosen.api_key === "required" && (choice === "clear" || (!keyChoice && !keyTyped()))) {
        return "This adapter needs an API key.";
      }
    }
    if (chosen.networked && !unlimited.input.checked && positiveWhole(timeout.value) === null) {
      return "Timeout: a whole number of seconds, 1 or more.";
    }
    return "";
  };

  const messageArea = element("div");
  const save = element("button", { type: "submit", class: "primary" }, editing ? "Save provider" : "Add provider");
  const guard = guardedButton(save, reason);
  adapterSelect.addEventListener("change", syncAdapter);
  syncAdapter();

  const form = element(
    "form",
    {
      class: "stack",
      onsubmit: (event) => {
        event.preventDefault();
        if (reason()) {
          return;
        }
        const chosen = descriptor();
        const name = editing ? provider.name : nameInput.value.trim();
        const update = { adapter: chosen.id };
        if (chosen.base_url !== "unused") {
          update.base_url = baseUrl.value.trim() || null;
        }
        if (chosen.api_key !== "unused") {
          const choice = keyChoice ? keyChoice.value : "replace";
          if (choice === "clear") {
            update.api_key = "clear";
          } else if (choice === "replace" && keyTyped()) {
            update.api_key = { set: keyTyped() };
          }
        }
        if (chosen.networked) {
          update.timeout_seconds = unlimited.input.checked ? null : positiveWhole(timeout.value);
        }
        if (optionBoxes.length) {
          update.options = Object.fromEntries(optionBoxes.map((box) => [box.key, box.input.checked]));
        }
        busy(save, messageArea, async () => {
          const result = await api("PUT", `/model/providers/${encodeURIComponent(name)}`, update);
          await modelChanged(result, editing ? `Saved provider “${name}”.` : `Added provider “${name}”. Choose one of its models below.`);
        }).finally(guard.sync);
      },
    },
    editing ? null : labelled("Name", nameInput, "1–32 lowercase letters, digits or “-”."),
    element("label", null, "Adapter", adapterHint, adapterSelect),
    baseUrlLabel,
    keyField,
    connection,
    optionsArea,
    element("div", { class: "actions" }, guard.element),
    messageArea,
  );
  // Every change re-checks the form; field visibility follows the choices.
  const onChange = () => {
    syncFields();
    guard.sync();
  };
  form.addEventListener("input", onChange);
  form.addEventListener("change", onChange);
  return form;
}

// Models (routes) ------------------------------------------------------------

/** A route with its keys in one order, so saved and edited lists compare. */
function normalizedRoute(route) {
  const normalized = { provider: route.provider, model: route.model };
  if (route.max_output_tokens !== undefined && route.max_output_tokens !== null) {
    normalized.max_output_tokens = route.max_output_tokens;
  }
  if (route.reasoning_effort) {
    normalized.reasoning_effort = route.reasoning_effort;
  }
  return normalized;
}

let modelListCounter = 0;

/** One model in the list: provider, model name and the options its adapter takes. */
function routeEditor(model, providers, route) {
  const initialProvider = route && providers.some((provider) => provider.name === route.provider)
    ? route.provider
    : providers[0].name;
  const providerSelect = select(
    providers.map((provider) => [provider.name, `${provider.name} (${adapterLabel(model, provider.adapter)})`]),
    initialProvider,
  );
  const listId = `model-options-${++modelListCounter}`;
  const choices = element("datalist", { id: listId });
  const modelInput = element("input", {
    type: "text",
    list: listId,
    value: route ? route.model : "",
    required: true,
    maxlength: 300,
    autocomplete: "off",
    spellcheck: "false",
    placeholder: "Model name as the provider knows it",
  });
  const modelHint = element("span", { class: "hint", "aria-live": "polite" });
  const maxTokens = element("input", {
    type: "number",
    min: 1,
    step: 1,
    inputmode: "numeric",
    placeholder: "default",
    value: route && route.max_output_tokens ? String(route.max_output_tokens) : "",
  });
  const maxTokensLabel = labelled("Longest answer (tokens)", maxTokens, "Empty: the provider's default.");
  const effort = select(
    [["", "default"], ...REASONING_EFFORTS.map((value) => [value, value])],
    route && route.reasoning_effort ? route.reasoning_effort : "",
  );
  const effortLabel = labelled("Reasoning effort", effort, "How hard the model thinks before answering.");
  const advanced = element("div", { class: "row" }, maxTokensLabel, effortLabel);

  let asked = 0;
  const fillModels = async (name) => {
    const ticket = ++asked;
    choices.replaceChildren();
    modelHint.textContent = `Asking ${name} for its models…`;
    try {
      const models = await providerModels(name);
      if (ticket !== asked) {
        return;
      }
      choices.replaceChildren(...models.map((value) => element("option", { value })));
      modelHint.textContent = models.length
        ? `${name} offers ${models.length} model${models.length === 1 ? "" : "s"}: pick one or type a name.`
        : `${name} listed no models; type the name.`;
    } catch (error) {
      if (ticket !== asked || isSignedOutError(error)) {
        return;
      }
      modelHint.textContent = `Could not ask ${name} for its models (${describeError(error)}); type the name.`;
    }
  };
  const syncProvider = () => {
    const provider = providers.find((candidate) => candidate.name === providerSelect.value);
    const descriptor = provider ? adapterById(model, provider.adapter) : null;
    maxTokensLabel.hidden = !descriptor || !descriptor.max_output_tokens;
    effortLabel.hidden = !descriptor || !descriptor.reasoning_effort;
    advanced.hidden = maxTokensLabel.hidden && effortLabel.hidden;
    fillModels(providerSelect.value);
  };
  providerSelect.addEventListener("change", () => {
    // Another provider's model names rarely fit.
    modelInput.value = "";
    syncProvider();
  });
  syncProvider();

  const position = element("span", { class: "route-position" });
  const buttons = element("div", { class: "actions" });
  const container = element(
    "li",
    { class: "route-item stack" },
    position,
    element(
      "div",
      { class: "row" },
      labelled("Provider", providerSelect),
      element("label", null, "Model", modelHint, modelInput, choices),
    ),
    advanced,
    buttons,
  );
  return {
    container,
    buttons,
    position,
    problem: () => {
      if (!modelInput.value.trim()) {
        return "choose or type a model name.";
      }
      if (!maxTokensLabel.hidden && maxTokens.value.trim() && positiveWhole(maxTokens.value) === null) {
        return "the longest answer must be a whole number of tokens, 1 or more.";
      }
      return "";
    },
    spec: () => {
      const spec = { provider: providerSelect.value, model: modelInput.value.trim() };
      if (!maxTokensLabel.hidden && maxTokens.value.trim()) {
        spec.max_output_tokens = positiveWhole(maxTokens.value);
      }
      if (!effortLabel.hidden && effort.value) {
        spec.reasoning_effort = effort.value;
      }
      return spec;
    },
  };
}

const SERVER_ASSISTANT_CONFIRM =
  "Use the server's assistant? The bot stops using its own models; the providers stay, so you can choose a model again later.";

function routesEditor(model) {
  const providers = chatProviders(model);
  const saved = (model.routes || []).map(normalizedRoute);
  const savedKey = JSON.stringify(saved);
  const editors = [];
  const list = element("ol", { class: "route-list" });

  const specs = () => editors.map((editor) => editor.spec());
  const dirty = () => JSON.stringify(specs()) !== savedKey;

  const add = element("button", { type: "button", class: "small" }, "Add a model");
  const addGuard = guardedButton(add, () => (providers.length ? "" : "Add a provider first."));

  const save = element("button", { type: "submit", class: "primary" }, "Save");
  const saveGuard = guardedButton(save, () => {
    for (const [index, editor] of editors.entries()) {
      const problem = editor.problem();
      if (problem) {
        return `${index === 0 ? "First choice" : `Fallback ${index}`}: ${problem}`;
      }
    }
    return dirty() ? "" : "Nothing changed.";
  });

  const useServer = element("button", { type: "button", class: "danger" }, "Use the server's assistant");
  const useServerGuard = guardedButton(useServer, () =>
    saved.length ? "" : "The bot already uses the server's assistant.",
  );

  const test = element("button", { type: "button" }, "Test");
  const testGuard = guardedButton(test, () => {
    if (!saved.length) {
      return "Save a model first.";
    }
    return dirty() ? "Save your changes first: the test uses the saved models." : "";
  });

  const messageArea = element("div");
  const testArea = element("div", { "aria-live": "polite" });

  const syncAll = () => {
    addGuard.sync();
    saveGuard.sync();
    useServerGuard.sync();
    testGuard.sync();
  };

  const emptyNote = emptyState("No model: the server's assistant answers.");
  const render = () => {
    emptyNote.hidden = editors.length > 0;
    list.hidden = editors.length === 0;
    list.replaceChildren(...editors.map((editor) => editor.container));
    editors.forEach((editor, index) => {
      editor.position.textContent = index === 0 ? "First choice" : `Fallback ${index}`;
      const move = (offset) => {
        const [moved] = editors.splice(index, 1);
        editors.splice(index + offset, 0, moved);
        render();
      };
      editor.buttons.replaceChildren(
        element("button", { type: "button", class: "small", disabled: index === 0, title: index === 0 ? "Already the first choice." : "Try earlier", onclick: () => move(-1) }, "↑ Up"),
        element("button", { type: "button", class: "small", disabled: index === editors.length - 1, title: index === editors.length - 1 ? "Already the last fallback." : "Try later", onclick: () => move(1) }, "↓ Down"),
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
      );
    });
    add.textContent = editors.length ? "Add a fallback model" : "Add a model";
    syncAll();
  };

  add.addEventListener("click", () => {
    if (!providers.length) {
      return;
    }
    editors.push(routeEditor(model, providers, null));
    render();
  });
  for (const route of model.routes || []) {
    if (providers.length) {
      editors.push(routeEditor(model, providers, route));
    }
  }

  const saveRoutes = async (routes) => {
    const result = await api("PUT", "/model/routes", { routes });
    await modelChanged(
      result,
      routes.length ? "Saved. The bot answers with these models." : "Saved. The bot uses the server's assistant again.",
    );
  };

  useServer.addEventListener("click", () => {
    if (!confirm(SERVER_ASSISTANT_CONFIRM)) {
      return;
    }
    busy(useServer, messageArea, () => saveRoutes([])).finally(syncAll);
  });

  test.addEventListener("click", () => {
    busy(test, testArea, async () => {
      testArea.replaceChildren(spinnerNotice("Asking the model…"));
      const result = await api("POST", "/model/test");
      testArea.replaceChildren(
        notice(
          "success",
          element("span", null, "Answered by "),
          element("code", null, String(result.model)),
          element("span", null, ": "),
          element("q", null, String(result.reply)),
        ),
      );
    }).finally(syncAll);
  });

  const form = element(
    "form",
    {
      class: "stack",
      onsubmit: (event) => {
        event.preventDefault();
        if (save.disabled) {
          return;
        }
        const routes = specs();
        if (!routes.length && !confirm(SERVER_ASSISTANT_CONFIRM)) {
          return;
        }
        busy(save, messageArea, () => saveRoutes(routes)).finally(syncAll);
      },
    },
    element(
      "p",
      { class: "hint" },
      "Models are tried in order: the first one answers, and the next one only when it fails. An empty list means the server's assistant answers.",
    ),
    providers.length ? null : element("p", { class: "hint" }, "Add a provider above to choose its models."),
    emptyNote,
    list,
    element("div", { class: "actions" }, addGuard.element),
    element("div", { class: "actions" }, saveGuard.element, testGuard.element, useServerGuard.element),
    messageArea,
    testArea,
  );
  form.addEventListener("input", syncAll);
  form.addEventListener("change", syncAll);
  render();
  return form;
}

// Instructions ---------------------------------------------------------------

/** Characters as the bot counts them (code points, not UTF-16 units). */
function characterCount(text) {
  return [...text].length;
}

function paintInstructions(message) {
  if (!state.cards) {
    return;
  }
  const body = state.cards.instructions.body;
  const loaded = state.instructions;
  if (!loaded) {
    body.replaceChildren(state.instructionsError ? errorNotice(state.instructionsError) : spinnerNotice("Loading…"));
    return;
  }
  const stored = typeof loaded.instructions === "string" ? loaded.instructions : "";
  const limit = Number(loaded.max_chars) || 8000;
  const usesOwnModel = Boolean(state.model && state.model.uses === "own");
  const messageArea = element("div");
  const textArea = element("textarea", {
    value: stored,
    "aria-label": "The bot's instructions",
    placeholder: "None: the server's assistant instructions apply.",
  });
  const count = element("span", { class: "char-count hint", "aria-live": "polite" });

  const saveButton = element("button", { type: "submit", class: "primary" }, "Save");
  const saveReason = () => {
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
    return "";
  };
  const save = guardedButton(saveButton, saveReason);
  const clearButton = element("button", { type: "button", class: "danger" }, "Clear");
  const clear = guardedButton(clearButton, () => (stored ? "" : "None set."));
  const sync = () => {
    const length = characterCount(textArea.value);
    count.textContent = `${length} / ${limit} characters`;
    count.classList.toggle("over", length > limit);
    save.sync();
    clear.sync();
  };
  textArea.addEventListener("input", sync);
  sync();

  const store = async (instructions, done) => {
    state.instructions = await api("PUT", "/instructions", { instructions });
    state.instructionsError = null;
    paintInstructions(done);
  };
  clearButton.addEventListener("click", () => {
    if (!confirm("Clear the bot's instructions? The server's assistant instructions will apply instead.")) {
      return;
    }
    busy(clearButton, messageArea, () => store(null, "Cleared.")).finally(sync);
  });

  const serverInstructions = typeof loaded.server_instructions === "string" && loaded.server_instructions
    ? loaded.server_instructions
    : null;
  body.replaceChildren(
    element(
      "p",
      { class: "row-inline" },
      usesOwnModel ? badge("own model", "success") : badge("server's assistant"),
      element(
        "span",
        null,
        usesOwnModel
          ? "The bot runs its own model, so the instructions below apply."
          : "The bot uses the server's assistant, so the server's instructions apply (set them in Mnemosyne's Administration, under General). The instructions below take effect once the bot has a model of its own.",
      ),
    ),
    element(
      "p",
      { class: "hint" },
      "Your text is added after the built-in prompt; the built-in rules always hold. When this is empty, the bot uses the server's assistant instructions.",
    ),
    message ? notice("success", message) : null,
    element(
      "form",
      {
        class: "stack",
        onsubmit: (event) => {
          event.preventDefault();
          if (saveReason()) {
            return;
          }
          busy(saveButton, messageArea, () => store(textArea.value, "Saved.")).finally(sync);
        },
      },
      labelled("The bot's instructions", textArea),
      count,
      element("div", { class: "actions" }, save.element, clear.element),
      messageArea,
    ),
    element(
      "details",
      // Open while the bot has none of its own: then these are the ones that apply.
      { class: "editor", open: !stored && Boolean(serverInstructions) },
      element("summary", null, "Server's assistant instructions"),
      serverInstructions
        ? element("pre", { class: "prompt-text" }, serverInstructions)
        : element("p", { class: "hint" }, "None: the server's assistant uses only its built-in prompt."),
    ),
    element(
      "details",
      { class: "editor" },
      element("summary", null, "Built-in prompt"),
      typeof loaded.builtin_prompt === "string" && loaded.builtin_prompt
        ? element("pre", { class: "prompt-text" }, loaded.builtin_prompt)
        : element("p", { class: "hint" }, "The server could not be reached, so its built-in prompt is not shown."),
    ),
  );
}

// Attention ------------------------------------------------------------------

function paintAttention() {
  const body = state.cards.attention.body;
  const status = state.status;
  if (!status) {
    body.replaceChildren(state.statusError ? errorNotice(state.statusError) : spinnerNotice("Loading…"));
    return;
  }
  const pushUrl = (status.attention && status.attention.push_url) || "";
  const messageArea = element("div");
  const connect = element("button", { type: "button", class: "primary" }, "Send attention events here");
  const guard = guardedButton(connect, () =>
    status.server && status.server.connected ? "" : "The bot is not connected to the server.",
  );
  connect.addEventListener("click", () => {
    busy(connect, messageArea, async () => {
      const result = await api("POST", "/attention/connect");
      messageArea.replaceChildren(
        notice(
          "success",
          "The server now sends attention events to this bot through the channel ",
          element("code", null, String(result.channel)),
          " at ",
          element("code", null, String(result.push_url)),
          ". The bot passes them to every linked chat.",
        ),
      );
    }).finally(guard.sync);
  });

  body.replaceChildren(
    element(
      "p",
      { class: "hint" },
      "The Mnemosyne server pushes trigger attention events to this address; the bot sends each one to every linked chat. "
        + "“Send attention events here” asks the server to set up a webhook channel named telegram for this address and to add it to notification channels.",
    ),
    labelled(
      "Push URL",
      element("input", { type: "text", readOnly: true, value: pushUrl, "aria-label": "Push URL" }),
      "The server must be able to reach this address.",
    ),
    element("div", { class: "actions" }, guard.element),
    messageArea,
  );
}

// ---------------------------------------------------------------------------
// Rendering

function render() {
  const root = document.getElementById("app");
  if (!state.token) {
    state.cards = null;
    root.replaceChildren(signInView());
    return;
  }
  root.replaceChildren(...dashboardView());
}

function start() {
  state.token = readStoredToken();
  render();
}

if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", start);
} else {
  start();
}
