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

const state = {
  token: null,
  flash: null,
  status: null,
  statusError: null,
  chats: null,
  chatsError: null,
  settings: null,
  settingsError: null,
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
  paintReminders();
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
    reminders: card("Reminders"),
    tokenKey: null,
  };
  const cards = state.cards;
  for (const name of ["status", "token", "chats", "settings", "reminders"]) {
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
    cards.reminders.node,
  );

  Promise.all([state.status ? Promise.resolve() : loadStatus(), loadChats(), loadSettings()])
    .then(() => {
      paintStatusDependents();
      paintSettings();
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
    ),
    server.error ? notice("error", `Server: ${server.error}`) : null,
    telegram.error ? notice("error", `Telegram: ${telegram.error}`) : null,
  );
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
      "Chats linked to the bot can talk to your memory and receive reminders. Linking needs a one-time code sent from the chat.",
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
    if (!confirm(`Unlink ${chatName(chat)}? It can no longer use the bot or receive reminders until it is paired again.`)) {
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

// Reminders ------------------------------------------------------------------

function paintReminders() {
  const body = state.cards.reminders.body;
  const status = state.status;
  if (!status) {
    body.replaceChildren(state.statusError ? errorNotice(state.statusError) : spinnerNotice("Loading…"));
    return;
  }
  const pushUrl = (status.reminders && status.reminders.push_url) || "";
  const messageArea = element("div");
  const connect = element("button", { type: "button", class: "primary" }, "Send reminders here");
  const guard = guardedButton(connect, () =>
    status.server && status.server.connected ? "" : "The bot is not connected to the server.",
  );
  connect.addEventListener("click", () => {
    busy(connect, messageArea, async () => {
      const result = await api("POST", "/reminders/connect");
      messageArea.replaceChildren(
        notice(
          "success",
          "The server now sends reminders to this bot through the channel ",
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
      "The Mnemosyne server pushes reminders to this address; the bot sends each one to every linked chat. "
        + "“Send reminders here” asks the server to set up a webhook channel named telegram for this address and to add it to the reminder channels.",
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
