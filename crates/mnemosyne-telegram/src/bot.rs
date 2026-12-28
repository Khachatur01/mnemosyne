//! What the bot does with a Telegram update: the commands of a linked chat,
//! conversation with the service's assistant for plain messages, button
//! presses, and attention events pushed by the service. A linked chat holds the
//! owner token; a chat that is not linked reaches nothing.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use mnemosyne_cli::{
    CliCaptureRequest, CliConverseTurn, CliError, CliFile, CliPage, CliSearchRequest,
    CliSourceFormat, MnemosyneRestClient,
};
use mnemosyne_core::{
    ChangeSet, ChangeSetStatus, ClarificationAnswer, ClarificationKind, ClarificationResponse,
    EntryTypeName,
};

use mnemosyne_llm::agent::{
    AssistantContext, PromptEntryType, ToolFuture, ToolRunner, assistant_tools, run_assistant,
};
use mnemosyne_llm::{ChatModel, ConversationMessage, LlmError};
use mnemosyne_notify::AttentionEvent;

use crate::api::{
    Button, CallbackQuery, MAX_DOWNLOAD_BYTES, Message, TelegramApi, TelegramConnector,
    TelegramError, TelegramFile, Update,
};
use crate::model::ModelError;
use crate::state::{BotState, LinkedChat, PendingAction, PendingCapture, StateError};

/// Telegram refuses messages over 4096 characters.
const MAX_MESSAGE_CHARS: usize = 3500;
const ITEMS_PER_LIST: usize = 5;
const CALLBACK_PREFIX: &str = "a:";
/// Wrong pairing codes a chat may send in a window before it must wait.
const MAX_WRONG_CODES: u32 = 5;
const WRONG_CODE_WINDOW: Duration = Duration::from_secs(15 * 60);
/// Telegram shows "typing…" for about five seconds.
const TYPING_REFRESH: Duration = Duration::from_secs(4);

const HELP: &str = "I keep your notes, tables, and triggers in Mnemosyne.\n\
\n\
Pair this chat first: make a code on the bot's page, then send\n\
/link CODE\n\
\n\
After that, just talk to me: ask about your people, projects and plans, tell me what \
to remember, create triggers, or review open ChangeSets.\n\
\n\
Send me voice messages, photos, and files (PDF, DOCX, text, audio): Mnemosyne transcribes or \
reads them and proposes ChangeSets for review.\n\
\n\
• /new — start a new conversation\n\
• /capture TEXT — capture a note into a ChangeSet\n\
• /changesets — review pending ChangeSets\n\
• /triggers — active triggers, with Done and Snooze\n\
• /brief — today's attention briefing\n\
• /search WORDS — find entries\n\
• /status — whether this chat is linked and triggers are on\n\
• /unlink — disconnect this chat";

#[derive(Debug, thiserror::Error)]
pub enum PushError {
    #[error("no chat is linked yet")]
    NotLinked,

    #[error("the bot has no Telegram token yet")]
    NoTelegram,

    #[error("{0}")]
    Telegram(#[from] TelegramError),

    #[error("{0}")]
    State(#[from] StateError),
}

/// An attention event as the service's webhook channel posts it.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct PushedAttention {
    pub event: AttentionEvent,
    pub message: String,
}

/// What a chat has said to the assistant lately. Kept in memory only: a
/// restart starts every conversation over.
struct Conversation {
    turns: Vec<CliConverseTurn>,
    last_used: Instant,
}

pub struct Bot {
    /// Connected while the bot has a Telegram token.
    telegram: RwLock<Option<Arc<dyn TelegramApi>>>,
    connect: TelegramConnector,
    state: Arc<BotState>,
    server_url: String,
    conversations: Mutex<HashMap<i64, Conversation>>,
    wrong_codes: Mutex<HashMap<i64, (u32, Instant)>>,
    last_error: Mutex<Option<String>>,
    /// The bot's own model; without one the service's assistant answers.
    own_model: RwLock<Option<Arc<dyn ChatModel>>>,
}

impl Bot {
    /// A bot with its state; it connects to Telegram when the state holds a token.
    pub fn new(
        connect: TelegramConnector,
        state: Arc<BotState>,
        server_url: impl Into<String>,
    ) -> Result<Self, StateError> {
        let telegram = match state.telegram_token()? {
            Some(token) => match connect(&token) {
                Ok(telegram) => Some(telegram),
                Err(error) => {
                    eprintln!("mnemosyne-telegram: {error}");
                    None
                }
            },
            None => None,
        };
        let own_model = crate::model::current(&state).unwrap_or_else(|error| {
            eprintln!("mnemosyne-telegram: the bot's model: {error}");
            None
        });
        Ok(Self {
            own_model: RwLock::new(own_model),
            telegram: RwLock::new(telegram),
            connect,
            state,
            server_url: server_url.into(),
            conversations: Mutex::new(HashMap::new()),
            wrong_codes: Mutex::new(HashMap::new()),
            last_error: Mutex::new(None),
        })
    }

    /// Builds the model again after its settings changed.
    pub fn reload_model(&self) -> Result<(), ModelError> {
        let model = crate::model::current(&self.state)?;
        *self.own_model.write().expect("model lock") = model;
        Ok(())
    }

    /// The bot's own model, if it has one.
    pub fn own_model(&self) -> Option<Arc<dyn ChatModel>> {
        self.own_model.read().expect("model lock").clone()
    }

    pub fn state(&self) -> &Arc<BotState> {
        &self.state
    }

    pub fn server_url(&self) -> &str {
        &self.server_url
    }

    fn telegram(&self) -> Option<Arc<dyn TelegramApi>> {
        self.telegram.read().expect("telegram lock").clone()
    }

    pub fn has_telegram(&self) -> bool {
        self.telegram().is_some()
    }

    /// Checks a Telegram token by asking who the bot is, keeps it and
    /// answers with it from now on; gives the bot's username.
    pub async fn set_telegram_token(&self, token: &str) -> Result<Option<String>, SetTokenError> {
        let telegram = (self.connect)(token)?;
        let username = telegram.get_me().await?;
        self.state.set_telegram_token(token, username.clone())?;
        *self.telegram.write().expect("telegram lock") = Some(telegram);
        self.note_poll_error(None);
        Ok(username)
    }

    /// Forgets the Telegram token: the bot stops answering.
    pub fn clear_telegram_token(&self) -> Result<(), StateError> {
        self.state.clear_telegram_token()?;
        *self.telegram.write().expect("telegram lock") = None;
        self.note_poll_error(None);
        Ok(())
    }

    /// Records how the last read from Telegram went, for the bot's page.
    pub fn note_poll_error(&self, error: Option<String>) {
        *self.last_error.lock().expect("error lock") = error;
    }

    pub fn last_poll_error(&self) -> Option<String> {
        self.last_error.lock().expect("error lock").clone()
    }

    /// The client the bot reaches the service with: the owner token it was
    /// given when the owner signed in on its page.
    pub fn client(&self) -> Result<MnemosyneRestClient, CliError> {
        match self.state.server_token() {
            Ok(Some(token)) => MnemosyneRestClient::new(&self.server_url, &token),
            Ok(None) => Err(CliError::Config(NOT_CONNECTED.to_owned())),
            Err(error) => Err(CliError::Config(error.to_string())),
        }
    }

    /// Reads Telegram's new updates once and handles them; returns how many.
    pub async fn poll_once(&self, timeout_seconds: u64) -> Result<usize, TelegramError> {
        let Some(telegram) = self.telegram() else {
            return Ok(0);
        };
        let updates = telegram
            .get_updates(self.state.next_update_id(), timeout_seconds)
            .await?;
        for update in &updates {
            self.handle_update(update).await;
            if let Err(error) = self.state.set_next_update_id(update.update_id + 1) {
                eprintln!("mnemosyne-telegram: {error}");
            }
        }
        self.report_finished_captures().await;
        Ok(updates.len())
    }

    /// Whether some chat waits for a file capture job; the bot then
    /// polls briefly so it can answer soon after.
    pub fn waits_for_captures(&self) -> bool {
        !self.state.pending_captures().is_empty()
    }

    /// Tells each chat what was captured in files read in the background.
    async fn report_finished_captures(&self) {
        for pending in self.state.pending_captures() {
            let Some(chat) = self.state.chat(pending.chat_id) else {
                let _ = self.state.forget_pending_capture(&pending.job_id);
                continue;
            };
            let Ok(client) = self.client_of(&chat) else {
                continue;
            };
            let job = match client.capture_job(&pending.job_id).await {
                Ok(job) if job.is_finished() => job,
                Ok(_) => continue,
                Err(error) if matches!(error.http_status(), Some(401 | 404)) => {
                    let _ = self.state.forget_pending_capture(&pending.job_id);
                    continue;
                }
                Err(error) => {
                    eprintln!("mnemosyne-telegram: {error}");
                    continue;
                }
            };
            let answer = match (&job.report, &job.error, job.state.as_str()) {
                (Some(report), _, _) if report.changeset_ids.is_empty() => format!(
                    "Nothing new to capture from that ({} part(s), {} rejected).",
                    report.parts,
                    report.rejected.len()
                ),
                (Some(report), _, _) => format!(
                    "Captured {} ChangeSet(s) with {} operation(s) for review.\nSee them with /changesets.",
                    report.changeset_ids.len(),
                    report.operations_total
                ),
                (None, Some(error), _) => format!("Could not read that: {error}"),
                (None, None, state) => format!("Capture stopped ({state})."),
            };
            self.reply(pending.chat_id, &answer).await;
            if let Err(error) = self.state.forget_pending_capture(&pending.job_id) {
                eprintln!("mnemosyne-telegram: {error}");
            }
        }
    }

    pub async fn handle_update(&self, update: &Update) {
        if let Some(message) = &update.message {
            self.handle_message(message).await;
        } else if let Some(query) = &update.callback_query {
            self.handle_callback(query).await;
        }
    }

    /// Sends an attention event to every linked chat (they all belong to the
    /// one owner), with Done and Snooze (10 min) buttons for non-digest events.
    pub async fn send_attention(&self, attention: &PushedAttention) -> Result<usize, PushError> {
        let event = &attention.event;
        let chats: Vec<i64> = self
            .state
            .linked_chats()
            .into_iter()
            .map(|(chat_id, _)| chat_id)
            .collect();
        if chats.is_empty() {
            return Err(PushError::NotLinked);
        }
        let telegram = self.telegram().ok_or(PushError::NoTelegram)?;
        let trigger_id = event.trigger_id.to_string();
        for chat_id in &chats {
            let mut buttons = Vec::new();
            if event.digest_events.is_empty() {
                let id = self.state.remember_action(
                    *chat_id,
                    PendingAction::TriggerDone {
                        trigger_id: trigger_id.clone(),
                    },
                )?;
                buttons.push(Button {
                    label: "Done".to_owned(),
                    data: format!("{CALLBACK_PREFIX}{id}"),
                });
                let id = self.state.remember_action(
                    *chat_id,
                    PendingAction::TriggerSnooze {
                        trigger_id: trigger_id.clone(),
                    },
                )?;
                buttons.push(Button {
                    label: "Snooze 10 min".to_owned(),
                    data: format!("{CALLBACK_PREFIX}{id}"),
                });
            }
            telegram
                .send_message(
                    *chat_id,
                    &clip(&attention.message, MAX_MESSAGE_CHARS),
                    &buttons,
                )
                .await?;
        }
        Ok(chats.len())
    }

    async fn reply(&self, chat_id: i64, text: &str) {
        self.reply_with(chat_id, text, &[]).await;
    }

    async fn reply_with(&self, chat_id: i64, text: &str, buttons: &[Button]) {
        let Some(telegram) = self.telegram() else {
            return;
        };
        if let Err(error) = telegram
            .send_message(chat_id, &clip(text, MAX_MESSAGE_CHARS), buttons)
            .await
        {
            eprintln!("mnemosyne-telegram: cannot answer chat {chat_id}: {error}");
        }
    }

    async fn handle_message(&self, message: &Message) {
        // Only private chats: a group would let its members act as the owner.
        if message.chat.kind != "private" {
            return;
        }
        let chat_id = message.chat.id;
        if let Some(photo) = message.photo.last() {
            match self.state.chat(chat_id) {
                Some(chat) => self.receive_photo(chat_id, &chat, message, photo).await,
                None => self.reply_not_linked(chat_id).await,
            }
            return;
        }
        if let Some((file, file_name)) = attached_file(message) {
            match self.state.chat(chat_id) {
                Some(chat) => {
                    self.receive_file(chat_id, &chat, message, file, file_name)
                        .await
                }
                None => self.reply_not_linked(chat_id).await,
            }
            return;
        }
        let Some(text) = message
            .text
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        else {
            self.reply(
                chat_id,
                "I read text, voice messages, audio and files; this I cannot use.",
            )
            .await;
            return;
        };
        let (command, argument) = split_command(text);
        match command {
            Some("start" | "help") => self.reply(chat_id, HELP).await,
            Some("link") => self.link(message, argument).await,
            Some(_) if self.state.chat(chat_id).is_none() => {
                self.reply_not_linked(chat_id).await;
            }
            Some("unlink") => self.unlink(chat_id).await,
            Some("status" | "whoami") => self.status(chat_id).await,
            Some("changesets") => self.changesets(chat_id).await,
            Some("triggers") => self.triggers(chat_id).await,
            Some("brief") => self.brief(chat_id).await,
            Some("search") => self.search(chat_id, argument).await,
            Some("new" | "reset") => {
                self.forget_conversation(chat_id);
                self.reply(chat_id, "Starting over. What is on your mind?")
                    .await;
            }
            Some("capture") if argument.is_empty() => {
                self.reply(chat_id, "Send /capture followed by the note.")
                    .await;
            }
            Some("capture") => {
                if let Some(chat) = self.state.chat(chat_id) {
                    self.capture(chat_id, &chat, message, argument).await;
                }
            }
            Some(_) => {
                self.reply(chat_id, "I do not know that command. Try /help.")
                    .await
            }
            None => match self.state.chat(chat_id) {
                Some(chat) => self.converse(chat_id, &chat, text).await,
                None => self.reply_not_linked(chat_id).await,
            },
        }
    }

    async fn reply_not_linked(&self, chat_id: i64) {
        self.reply(
            chat_id,
            "This chat is not linked yet. Make a pairing code on the bot's page, \
             then send /link CODE.",
        )
        .await;
    }

    async fn link(&self, message: &Message, argument: &str) {
        let chat_id = message.chat.id;
        if argument.is_empty() {
            self.reply(
                chat_id,
                "Send /link followed by the code, like /link ABCD-EFGH-2345.",
            )
            .await;
            return;
        }
        if self.too_many_wrong_codes(chat_id) {
            self.reply(
                chat_id,
                "Too many wrong codes. Wait a few minutes and try again.",
            )
            .await;
            return;
        }
        match self.state.redeem_pairing_code(argument) {
            Ok(true) => {}
            Ok(false) => {
                self.note_wrong_code(chat_id);
                self.reply(
                    chat_id,
                    "That code is unknown, used or expired. Make a new one on the bot's page.",
                )
                .await;
                return;
            }
            Err(error) => {
                self.reply(chat_id, &format!("I could not check the code: {error}"))
                    .await;
                return;
            }
        }
        let label = match (&message.chat.username, &message.chat.first_name) {
            (Some(username), _) => Some(format!("@{username}")),
            (None, Some(name)) => Some(name.clone()),
            (None, None) => None,
        };
        // Linking again replaces the earlier link.
        if let Err(error) = self.state.link(chat_id, LinkedChat::new(label)) {
            self.reply(chat_id, &format!("I could not save the link: {error}"))
                .await;
            return;
        }
        self.reply(chat_id, "Linked. Talk to me about anything, or see /help.")
            .await;
    }

    fn too_many_wrong_codes(&self, chat_id: i64) -> bool {
        let wrong = self.wrong_codes.lock().expect("wrong codes lock");
        matches!(wrong.get(&chat_id), Some((count, since)) if *count >= MAX_WRONG_CODES && since.elapsed() < WRONG_CODE_WINDOW)
    }

    fn note_wrong_code(&self, chat_id: i64) {
        let mut wrong = self.wrong_codes.lock().expect("wrong codes lock");
        let entry = wrong.entry(chat_id).or_insert((0, Instant::now()));
        if entry.1.elapsed() >= WRONG_CODE_WINDOW {
            *entry = (0, Instant::now());
        }
        entry.0 += 1;
    }

    /// Forgets the chat: it can no longer reach the owner's notes.
    async fn unlink(&self, chat_id: i64) {
        match self.state.unlink(chat_id) {
            Ok(Some(_)) => {
                self.reply(
                    chat_id,
                    "Unlinked. This chat can no longer reach your notes.",
                )
                .await;
            }
            Ok(None) => self.reply_not_linked(chat_id).await,
            Err(error) => {
                self.reply(chat_id, &format!("I could not save that: {error}"))
                    .await;
            }
        }
    }

    /// The client for a linked chat: every chat acts with the bot's token.
    fn client_of(&self, _chat: &LinkedChat) -> Result<MnemosyneRestClient, CliError> {
        self.client()
    }

    /// Tells the owner what went wrong.
    async fn report_failure(&self, chat_id: i64, error: &CliError) {
        if error.http_status() == Some(401) {
            self.reply(chat_id, TOKEN_REFUSED).await;
        } else {
            self.reply(chat_id, &explain(error)).await;
        }
    }

    /// Asks the service whether the chat's token still works and whether it
    /// can evaluate/deliver triggers.
    async fn status(&self, chat_id: i64) {
        let Some(chat) = self.state.chat(chat_id) else {
            return self.reply_not_linked(chat_id).await;
        };
        let session = match self.client_of(&chat) {
            Ok(client) => client.session().await,
            Err(error) => Err(error),
        };
        match session {
            Ok(session) => {
                let triggers = if session.triggers_available {
                    "Triggers are on: attention events arrive here when a channel points at this bot."
                } else {
                    "Triggers are off at the service."
                };
                self.reply(
                    chat_id,
                    &format!("This chat is linked to Mnemosyne.\n{triggers}"),
                )
                .await;
            }
            Err(error) => self.report_failure(chat_id, &error).await,
        }
    }

    /// Shows "typing…" until the task is aborted.
    fn keep_typing(&self, chat_id: i64) -> tokio::task::JoinHandle<()> {
        let telegram = self.telegram();
        tokio::spawn(async move {
            let Some(telegram) = telegram else {
                return;
            };
            loop {
                let _ = telegram.send_typing(chat_id).await;
                tokio::time::sleep(TYPING_REFRESH).await;
            }
        })
    }

    /// Sends the conversation so far and this message to the assistant and
    /// passes on its answer. A failed answer leaves the conversation as it was.
    async fn converse(&self, chat_id: i64, chat: &LinkedChat, text: &str) {
        let client = match self.client_of(chat) {
            Ok(client) => client,
            Err(error) => return self.report_failure(chat_id, &error).await,
        };
        let mut turns = self.conversation(chat_id);
        turns.push(CliConverseTurn::owner(text));
        let typing = self.keep_typing(chat_id);
        let answer = match self.own_model() {
            Some(model) => {
                answer_with(&client, model.as_ref(), self.state.instructions(), &turns).await
            }
            None => client
                .converse(&turns)
                .await
                .map(|answer| answer.reply)
                .map_err(AnswerError::Service),
        };
        typing.abort();
        match answer {
            Ok(reply) => {
                turns.push(CliConverseTurn::assistant(reply.clone()));
                self.keep_conversation(chat_id, turns);
                for part in split_message(&reply, MAX_MESSAGE_CHARS) {
                    self.reply(chat_id, &part).await;
                }
            }
            Err(AnswerError::Model(error)) => {
                self.reply(
                    chat_id,
                    &format!(
                        "The bot's model failed: {error}\n/capture TEXT still saves a note for later."
                    ),
                )
                .await;
            }
            Err(AnswerError::Service(error)) if matches!(error.http_status(), Some(502..=504)) => {
                self.reply(
                    chat_id,
                    &format!(
                        "{}\nThe assistant's model is not available. /capture TEXT still saves a note for later.",
                        explain(&error)
                    ),
                )
                .await;
            }
            Err(AnswerError::Service(error)) => self.report_failure(chat_id, &error).await,
        }
    }

    /// The chat's recent turns; none when it has been idle too long.
    fn conversation(&self, chat_id: i64) -> Vec<CliConverseTurn> {
        let idle = Duration::from_secs(self.state.settings().idle_hours * 60 * 60);
        let conversations = self.conversations.lock().expect("conversations lock");
        conversations
            .get(&chat_id)
            .filter(|conversation| conversation.last_used.elapsed() < idle)
            .map(|conversation| conversation.turns.clone())
            .unwrap_or_default()
    }

    fn keep_conversation(&self, chat_id: i64, mut turns: Vec<CliConverseTurn>) {
        let kept = self.state.settings().conversation_turns;
        if turns.len() > kept {
            turns.drain(..turns.len() - kept);
        }
        self.conversations
            .lock()
            .expect("conversations lock")
            .insert(
                chat_id,
                Conversation {
                    turns,
                    last_used: Instant::now(),
                },
            );
    }

    fn forget_conversation(&self, chat_id: i64) {
        self.conversations
            .lock()
            .expect("conversations lock")
            .remove(&chat_id);
    }

    async fn capture(&self, chat_id: i64, chat: &LinkedChat, message: &Message, text: &str) {
        let client = match self.client_of(chat) {
            Ok(client) => client,
            Err(error) => return self.report_failure(chat_id, &error).await,
        };
        let request = CliCaptureRequest {
            source_kind: "telegram".to_owned(),
            source_reference: format!("chat-{chat_id}/message-{}", message.message_id),
            format: CliSourceFormat::Text,
            content: text.to_owned(),
            attachment_refs: Vec::new(),
            captured_at: None,
            owner_names: Vec::new(),
            sensitive: false,
        };
        let typing = self.keep_typing(chat_id);
        let outcome = client.capture(&request).await;
        typing.abort();
        match outcome {
            Ok(changeset) => self.send_changeset_summary(chat_id, &changeset).await,
            Err(error) => self.report_failure(chat_id, &error).await,
        }
    }

    async fn receive_photo(
        &self,
        chat_id: i64,
        chat: &LinkedChat,
        message: &Message,
        photo: &TelegramFile,
    ) {
        if photo
            .file_size
            .is_some_and(|size| size > MAX_DOWNLOAD_BYTES)
        {
            return self
                .reply(
                    chat_id,
                    "Telegram lets bots download files of at most 20 MB; this one is larger.",
                )
                .await;
        }
        let client = match self.client_of(chat) {
            Ok(client) => client,
            Err(error) => return self.report_failure(chat_id, &error).await,
        };
        let Some(telegram) = self.telegram() else {
            return;
        };
        let typing = self.keep_typing(chat_id);
        let bytes = match telegram.download_file(&photo.file_id).await {
            Ok(bytes) => bytes,
            Err(error) => {
                typing.abort();
                return self
                    .reply(
                        chat_id,
                        &format!("I could not fetch the photo from Telegram: {error}"),
                    )
                    .await;
            }
        };
        let filename = photo
            .file_name
            .clone()
            .unwrap_or_else(|| format!("photo-{}.jpg", message.message_id));
        let mime = photo.mime_type.as_deref().or(Some("image/jpeg"));
        let attachment = match client.put_attachment(bytes, Some(&filename), mime).await {
            Ok(meta) => meta,
            Err(error) => {
                typing.abort();
                return self.report_failure(chat_id, &error).await;
            }
        };
        let content = message
            .caption
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Captured photo attachment")
            .to_owned();
        let request = CliCaptureRequest {
            source_kind: "telegram".to_owned(),
            source_reference: format!("chat-{chat_id}/message-{}", message.message_id),
            format: CliSourceFormat::Text,
            content,
            attachment_refs: vec![attachment.attachment_ref],
            captured_at: None,
            owner_names: Vec::new(),
            sensitive: false,
        };
        let outcome = client.capture(&request).await;
        typing.abort();
        match outcome {
            Ok(changeset) => self.send_changeset_summary(chat_id, &changeset).await,
            Err(error) => self.report_failure(chat_id, &error).await,
        }
    }

    /// Sends a voice message, audio or file to Mnemosyne: voice/audio is
    /// transcribed and routed through `POST /v1/capture`; documents go to
    /// `POST /v1/capture/file`.
    async fn receive_file(
        &self,
        chat_id: i64,
        chat: &LinkedChat,
        message: &Message,
        file: &TelegramFile,
        file_name: String,
    ) {
        if file.file_size.is_some_and(|size| size > MAX_DOWNLOAD_BYTES) {
            return self
                .reply(
                    chat_id,
                    "Telegram lets bots download files of at most 20 MB; this one is larger.",
                )
                .await;
        }
        let client = match self.client_of(chat) {
            Ok(client) => client,
            Err(error) => return self.report_failure(chat_id, &error).await,
        };
        let Some(telegram) = self.telegram() else {
            return;
        };
        let typing = self.keep_typing(chat_id);
        let bytes = match telegram.download_file(&file.file_id).await {
            Ok(bytes) => bytes,
            Err(error) => {
                typing.abort();
                return self
                    .reply(
                        chat_id,
                        &format!("I could not fetch the file from Telegram: {error}"),
                    )
                    .await;
            }
        };
        let upload = CliFile {
            file_name: file_name.clone(),
            media_type: file.mime_type.clone(),
            bytes,
        };
        let reference = format!("chat-{chat_id}/message-{}", message.message_id);

        if message.voice.is_some() || message.audio.is_some() {
            let transcript = match client.transcribe(upload, false).await {
                Ok(t) => t,
                Err(error) => {
                    typing.abort();
                    let reply = match error.http_status() {
                        Some(503) => format!(
                            "{}\nFor voice messages Mnemosyne needs a speech-to-text model: route `transcribe` in Administration → Models.",
                            explain(&error)
                        ),
                        Some(401) => TOKEN_REFUSED.to_owned(),
                        _ => explain(&error),
                    };
                    return self.reply(chat_id, &reply).await;
                }
            };
            for part in split_message(&format!("Heard:\n{}", transcript.text), MAX_MESSAGE_CHARS) {
                self.reply(chat_id, &part).await;
            }
            let outcome = client
                .capture(&CliCaptureRequest {
                    source_kind: "voice".to_owned(),
                    source_reference: reference,
                    format: CliSourceFormat::Text,
                    content: transcript.text,
                    attachment_refs: Vec::new(),
                    captured_at: None,
                    owner_names: Vec::new(),
                    sensitive: false,
                })
                .await;
            typing.abort();
            return match outcome {
                Ok(changeset) => self.send_changeset_summary(chat_id, &changeset).await,
                Err(error) => self.report_failure(chat_id, &error).await,
            };
        }

        let outcome = client
            .capture_file(upload, Some("telegram"), Some(&reference), false)
            .await;
        typing.abort();
        let response = match outcome {
            Ok(response) => response,
            Err(error) => {
                let reply = match error.http_status() {
                    Some(415) | Some(413) => {
                        format!("Mnemosyne cannot use `{file_name}`. {}", explain(&error))
                    }
                    Some(503) => format!(
                        "{}\nFor voice messages Mnemosyne needs a speech-to-text model: route `transcribe` in Administration → Models.",
                        explain(&error)
                    ),
                    Some(401) => TOKEN_REFUSED.to_owned(),
                    _ => explain(&error),
                };
                return self.reply(chat_id, &reply).await;
            }
        };
        if let Some(transcript) = &response.transcript {
            for part in split_message(&format!("Heard:\n{transcript}"), MAX_MESSAGE_CHARS) {
                self.reply(chat_id, &part).await;
            }
        }
        if let Err(error) = self.state.add_pending_capture(PendingCapture {
            chat_id,
            job_id: response.job.job_id.clone(),
        }) {
            eprintln!("mnemosyne-telegram: {error}");
        }
        let read_as = match response.read_as.as_str() {
            "audio" => "Reading what you said",
            "pdf" => "Reading the PDF",
            "docx" => "Reading the document",
            _ => "Reading it",
        };
        self.reply(
            chat_id,
            &format!("{read_as}; I will tell you here what I find."),
        )
        .await;
    }

    async fn send_changeset_summary(&self, chat_id: i64, cs: &ChangeSet) {
        let cs_id = cs.id.to_string();
        match cs.status {
            ChangeSetStatus::Applied => {
                let text = format!(
                    "Applied: {}\n({} operation(s), {})",
                    cs.summary,
                    cs.operations.len(),
                    cs.id
                );
                let mut buttons = Vec::new();
                if let Some(id) = self.remember(
                    chat_id,
                    PendingAction::ChangeSetRevert {
                        changeset_id: cs_id,
                    },
                ) {
                    buttons.push(Button {
                        label: "Undo".to_owned(),
                        data: format!("{CALLBACK_PREFIX}{id}"),
                    });
                }
                self.reply_with(chat_id, &text, &buttons).await;
            }
            ChangeSetStatus::NeedsClarification => {
                let unresolved = cs.clarifications.iter().find(|q| q.answer.is_none());
                let Some(question) = unresolved else {
                    self.reply(
                        chat_id,
                        &format!("Needs clarification ({}): {}", cs.id, cs.summary),
                    )
                    .await;
                    return;
                };
                let mut text = format!("Needs clarification ({}):\n{}", cs.id, question.prompt);
                let mut buttons = Vec::new();
                match &question.kind {
                    ClarificationKind::AmbiguousEntity { candidates, .. } => {
                        for cand in candidates {
                            let label = match &cand.detail {
                                Some(detail) => format!("{} ({detail})", cand.label),
                                None => cand.label.clone(),
                            };
                            if let Some(id) = self.remember(
                                chat_id,
                                PendingAction::ChangeSetResolve {
                                    changeset_id: cs_id.clone(),
                                    question_id: question.question_id.clone(),
                                    answer: ClarificationAnswer::SelectEntity {
                                        entry_id: cand.entry_id.clone(),
                                    },
                                },
                            ) {
                                buttons.push(Button {
                                    label: clip(&label, 32),
                                    data: format!("{CALLBACK_PREFIX}{id}"),
                                });
                            }
                        }
                        if let Some(id) = self.remember(
                            chat_id,
                            PendingAction::ChangeSetResolve {
                                changeset_id: cs_id.clone(),
                                question_id: question.question_id.clone(),
                                answer: ClarificationAnswer::CreateNewEntity {
                                    title: None,
                                    entry_type: None,
                                },
                            },
                        ) {
                            buttons.push(Button {
                                label: "Create new".to_owned(),
                                data: format!("{CALLBACK_PREFIX}{id}"),
                            });
                        }
                        if let Some(id) = self.remember(
                            chat_id,
                            PendingAction::ChangeSetResolve {
                                changeset_id: cs_id,
                                question_id: question.question_id.clone(),
                                answer: ClarificationAnswer::SkipOperation,
                            },
                        ) {
                            buttons.push(Button {
                                label: "Skip".to_owned(),
                                data: format!("{CALLBACK_PREFIX}{id}"),
                            });
                        }
                    }
                    ClarificationKind::ConfirmNewEntity {
                        mention,
                        proposed_type,
                    } => {
                        if let Some(ty) = proposed_type {
                            if let Some(id) = self.remember(
                                chat_id,
                                PendingAction::ChangeSetResolve {
                                    changeset_id: cs_id.clone(),
                                    question_id: question.question_id.clone(),
                                    answer: ClarificationAnswer::CreateNewEntity {
                                        title: None,
                                        entry_type: Some(ty.clone()),
                                    },
                                },
                            ) {
                                buttons.push(Button {
                                    label: clip(&format!("Create {ty} {mention}"), 32),
                                    data: format!("{CALLBACK_PREFIX}{id}"),
                                });
                            }
                        } else {
                            let mut candidate_types: Vec<EntryTypeName> = Vec::new();
                            if let Ok(client) = self.client()
                                && let Ok(session) = client.session().await
                            {
                                for entry_type in &session.entry_types {
                                    if entry_type["identifiable"].as_bool() == Some(true)
                                        && let Some(name) = entry_type["name"].as_str()
                                        && let Ok(parsed) = EntryTypeName::new(name)
                                    {
                                        candidate_types.push(parsed);
                                    }
                                }
                            }
                            if candidate_types.is_empty() {
                                for fallback in
                                    ["person", "organization", "project", "place", "asset"]
                                {
                                    if let Ok(parsed) = EntryTypeName::new(fallback) {
                                        candidate_types.push(parsed);
                                    }
                                }
                            }
                            if let Ok(concept) = EntryTypeName::new("concept")
                                && !candidate_types.contains(&concept)
                            {
                                candidate_types.push(concept);
                            }
                            for ty in candidate_types.into_iter().take(6) {
                                if let Some(id) = self.remember(
                                    chat_id,
                                    PendingAction::ChangeSetResolve {
                                        changeset_id: cs_id.clone(),
                                        question_id: question.question_id.clone(),
                                        answer: ClarificationAnswer::CreateNewEntity {
                                            title: None,
                                            entry_type: Some(ty.clone()),
                                        },
                                    },
                                ) {
                                    buttons.push(Button {
                                        label: clip(&format!("Create {ty} {mention}"), 32),
                                        data: format!("{CALLBACK_PREFIX}{id}"),
                                    });
                                }
                            }
                        }
                        if let Some(id) = self.remember(
                            chat_id,
                            PendingAction::ChangeSetResolve {
                                changeset_id: cs_id,
                                question_id: question.question_id.clone(),
                                answer: ClarificationAnswer::SkipOperation,
                            },
                        ) {
                            buttons.push(Button {
                                label: "Skip".to_owned(),
                                data: format!("{CALLBACK_PREFIX}{id}"),
                            });
                        }
                    }
                    ClarificationKind::MissingField { field, .. } => {
                        text.push_str(&format!(
                            "\nMissing required field `{field}` — resolve via web/CLI or skip."
                        ));
                        if let Some(id) = self.remember(
                            chat_id,
                            PendingAction::ChangeSetResolve {
                                changeset_id: cs_id,
                                question_id: question.question_id.clone(),
                                answer: ClarificationAnswer::SkipOperation,
                            },
                        ) {
                            buttons.push(Button {
                                label: "Skip".to_owned(),
                                data: format!("{CALLBACK_PREFIX}{id}"),
                            });
                        }
                    }
                }
                self.reply_with(chat_id, &text, &buttons).await;
            }
            ChangeSetStatus::PendingReview => {
                let text = format!(
                    "Pending review ({}):\n{}\n({} operation(s))",
                    cs.id,
                    cs.summary,
                    cs.operations.len()
                );
                let mut buttons = Vec::new();
                if let Some(id) = self.remember(
                    chat_id,
                    PendingAction::ChangeSetCommit {
                        changeset_id: cs_id.clone(),
                    },
                ) {
                    buttons.push(Button {
                        label: "Confirm".to_owned(),
                        data: format!("{CALLBACK_PREFIX}{id}"),
                    });
                }
                if let Some(id) = self.remember(
                    chat_id,
                    PendingAction::ChangeSetReject {
                        changeset_id: cs_id,
                    },
                ) {
                    buttons.push(Button {
                        label: "Reject".to_owned(),
                        data: format!("{CALLBACK_PREFIX}{id}"),
                    });
                }
                self.reply_with(chat_id, &text, &buttons).await;
            }
            ChangeSetStatus::Reverted => {
                self.reply(chat_id, &format!("Reverted ({}): {}", cs.id, cs.summary))
                    .await;
            }
            ChangeSetStatus::Rejected => {
                self.reply(chat_id, &format!("Rejected ({}): {}", cs.id, cs.summary))
                    .await;
            }
        }
    }

    async fn changesets(&self, chat_id: i64) {
        let Some(chat) = self.state.chat(chat_id) else {
            return self.reply_not_linked(chat_id).await;
        };
        let client = match self.client_of(&chat) {
            Ok(client) => client,
            Err(error) => return self.report_failure(chat_id, &error).await,
        };
        let page = CliPage {
            limit: Some(10),
            offset: None,
        };
        let listing = match client.list_changesets(None, page).await {
            Ok(listing) => listing,
            Err(error) => return self.report_failure(chat_id, &error).await,
        };
        let open: Vec<ChangeSet> = listing
            .changesets
            .into_iter()
            .filter(|cs| {
                matches!(
                    cs.status,
                    ChangeSetStatus::NeedsClarification | ChangeSetStatus::PendingReview
                )
            })
            .take(ITEMS_PER_LIST)
            .collect();
        if open.is_empty() {
            self.reply(chat_id, "No open ChangeSets to review.").await;
            return;
        }
        for cs in &open {
            self.send_changeset_summary(chat_id, cs).await;
        }
    }

    /// `/triggers`: active triggers, each with Done and Snooze (10 min) buttons.
    async fn triggers(&self, chat_id: i64) {
        let Some(chat) = self.state.chat(chat_id) else {
            return self.reply_not_linked(chat_id).await;
        };
        let client = match self.client_of(&chat) {
            Ok(client) => client,
            Err(error) => return self.report_failure(chat_id, &error).await,
        };
        let page = CliPage {
            limit: Some(ITEMS_PER_LIST),
            offset: None,
        };
        let listing = match client.list_triggers(Some("armed"), None, None, page).await {
            Ok(listing) => listing,
            Err(error) => return self.report_failure(chat_id, &error).await,
        };
        let triggers = listing["triggers"].as_array().cloned().unwrap_or_default();
        if triggers.is_empty() {
            return self.reply(chat_id, "No active triggers.").await;
        }
        for trig in &triggers {
            let Some(trigger_id) = trig["trigger_id"].as_str() else {
                continue;
            };
            let title = trig["title"].as_str().unwrap_or("(untitled)");
            let kind = trig["condition"]["kind"].as_str().unwrap_or("trigger");
            let state_label = trig["state"]["state"]
                .as_str()
                .or_else(|| trig["state"].as_str())
                .unwrap_or("armed");
            let when = trig["condition"]["due"]
                .as_str()
                .map(|due| format!("due {due}"))
                .or_else(|| {
                    trig["next_eval_at"]
                        .as_str()
                        .map(|next| format!("next {next}"))
                })
                .unwrap_or_else(|| kind.to_owned());
            let mut text = format!("{title} [{kind}/{state_label}] — {when}");
            if let Some(entities) = trig["linked_entities"].as_array()
                && !entities.is_empty()
            {
                let ids: Vec<&str> = entities.iter().filter_map(|v| v.as_str()).collect();
                if !ids.is_empty() {
                    text.push_str(&format!("\n[{}]", ids.join(", ")));
                }
            }
            let mut buttons = Vec::new();
            for (label, action) in [
                (
                    "Done",
                    PendingAction::TriggerDone {
                        trigger_id: trigger_id.to_owned(),
                    },
                ),
                (
                    "Snooze 10 min",
                    PendingAction::TriggerSnooze {
                        trigger_id: trigger_id.to_owned(),
                    },
                ),
            ] {
                if let Some(id) = self.remember(chat_id, action) {
                    buttons.push(Button {
                        label: label.to_owned(),
                        data: format!("{CALLBACK_PREFIX}{id}"),
                    });
                }
            }
            self.reply_with(chat_id, &text, &buttons).await;
        }
    }

    /// `/brief`: today's attention briefing (due triggers, drift warnings, stale entries).
    async fn brief(&self, chat_id: i64) {
        let Some(chat) = self.state.chat(chat_id) else {
            return self.reply_not_linked(chat_id).await;
        };
        let client = match self.client_of(&chat) {
            Ok(client) => client,
            Err(error) => return self.report_failure(chat_id, &error).await,
        };
        let report = match client.get_briefing(Some("today"), None).await {
            Ok(report) => report,
            Err(error) => return self.report_failure(chat_id, &error).await,
        };
        let due = report["due_triggers"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let drifts = report["drift_warnings"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let stale = report["stale_entries"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if due.is_empty() && drifts.is_empty() && stale.is_empty() {
            return self
                .reply(chat_id, "Nothing due in today's briefing.")
                .await;
        }
        let mut lines = vec![format!(
            "Today's briefing ({}):",
            report["today"].as_str().unwrap_or("today")
        )];
        if !due.is_empty() {
            lines.push(format!("Due triggers ({}):", due.len()));
            for trig in due.iter().take(ITEMS_PER_LIST) {
                lines.push(format!(
                    "• {} [{}]",
                    trig["title"].as_str().unwrap_or("(untitled)"),
                    trig["condition"]["kind"].as_str().unwrap_or("trigger")
                ));
            }
        }
        if !drifts.is_empty() {
            lines.push(format!("Drift warnings ({}):", drifts.len()));
            for drift in drifts.iter().take(ITEMS_PER_LIST) {
                let name = drift["entity_title"]
                    .as_str()
                    .or_else(|| drift["entity_id"].as_str())
                    .unwrap_or("(entity)");
                lines.push(format!(
                    "• {} ({}d silent)",
                    name,
                    drift["silence_days"].as_i64().unwrap_or(0)
                ));
            }
        }
        if !stale.is_empty() {
            lines.push(format!("Stale entries ({}):", stale.len()));
            for entry in stale.iter().take(ITEMS_PER_LIST) {
                lines.push(format!(
                    "• {} (stale {})",
                    entry["title"].as_str().unwrap_or("(entry)"),
                    entry["stale_after"].as_str().unwrap_or("")
                ));
            }
        }
        self.reply(chat_id, &lines.join("\n")).await;
    }
    async fn search(&self, chat_id: i64, query: &str) {
        let Some(chat) = self.state.chat(chat_id) else {
            return self.reply_not_linked(chat_id).await;
        };
        if query.is_empty() {
            return self
                .reply(chat_id, "Send /search followed by what to look for.")
                .await;
        }
        let client = match self.client_of(&chat) {
            Ok(client) => client,
            Err(error) => return self.report_failure(chat_id, &error).await,
        };
        let request = CliSearchRequest {
            query: query.to_owned(),
            entry_types: Vec::new(),
            is_entity: None,
            include_archived: false,
            as_of_date: None,
            limit: Some(ITEMS_PER_LIST),
            offset: None,
        };
        match client.search(&request).await {
            Ok(response) if response.hits.is_empty() => {
                self.reply(chat_id, "Nothing found.").await;
            }
            Ok(response) => {
                let lines: Vec<String> = response
                    .hits
                    .iter()
                    .map(|hit| {
                        format!(
                            "• {} ({})\n  {}",
                            hit.title,
                            hit.entry_type,
                            clip(&hit.snippet.replace('\n', " "), 160)
                        )
                    })
                    .collect();
                self.reply(chat_id, &lines.join("\n")).await;
            }
            Err(error) => self.report_failure(chat_id, &error).await,
        }
    }

    fn remember(&self, chat_id: i64, action: PendingAction) -> Option<String> {
        self.state
            .remember_action(chat_id, action)
            .map_err(|error| eprintln!("mnemosyne-telegram: {error}"))
            .ok()
    }

    async fn handle_callback(&self, query: &CallbackQuery) {
        let answer = |text: String| async move {
            if let Some(telegram) = self.telegram()
                && let Err(error) = telegram.answer_callback(&query.id, &text).await
            {
                eprintln!("mnemosyne-telegram: cannot answer a button: {error}");
            }
        };
        let Some(message) = &query.message else {
            return answer("That button is no longer available.".to_owned()).await;
        };
        let chat_id = message.chat.id;
        if message.chat.kind != "private" {
            return;
        }
        let Some(chat) = self.state.chat(chat_id) else {
            return answer("This chat is not linked.".to_owned()).await;
        };
        let Some(id) = query
            .data
            .as_deref()
            .and_then(|data| data.strip_prefix(CALLBACK_PREFIX))
        else {
            return answer("I do not know that button.".to_owned()).await;
        };
        let Some(action) = self.state.pending_action(chat_id, id) else {
            return answer("That button has expired.".to_owned()).await;
        };
        let client = match self.client_of(&chat) {
            Ok(client) => client,
            Err(error) => return answer(explain(&error)).await,
        };
        let mut follow_up: Option<ChangeSet> = None;
        let outcome = match &action {
            PendingAction::ChangeSetRevert { changeset_id } => {
                client.revert_changeset(changeset_id).await.map(|cs| {
                    follow_up = Some(cs);
                    "Reverted.".to_owned()
                })
            }
            PendingAction::ChangeSetCommit { changeset_id } => {
                client.commit_changeset(changeset_id, None).await.map(|cs| {
                    follow_up = Some(cs);
                    "Committed.".to_owned()
                })
            }
            PendingAction::ChangeSetReject { changeset_id } => {
                client.reject_changeset(changeset_id, None).await.map(|cs| {
                    follow_up = Some(cs);
                    "Rejected.".to_owned()
                })
            }
            PendingAction::ChangeSetResolve {
                changeset_id,
                question_id,
                answer,
            } => client
                .resolve_changeset(
                    changeset_id,
                    &[ClarificationResponse {
                        question_id: question_id.clone(),
                        answer: answer.clone(),
                    }],
                )
                .await
                .map(|cs| {
                    follow_up = Some(cs);
                    "Resolved.".to_owned()
                }),
            PendingAction::TriggerDone { trigger_id } => client
                .done_trigger(trigger_id)
                .await
                .map(|_| "Done.".to_owned()),
            PendingAction::TriggerSnooze { trigger_id } => client
                .snooze_trigger(trigger_id, None, None)
                .await
                .map(|_| "Snoozed for 10 minutes.".to_owned()),
        };
        match outcome {
            Ok(text) => {
                if let Err(error) = self.state.forget_action(chat_id, id) {
                    eprintln!("mnemosyne-telegram: {error}");
                }
                answer(text).await;
                if let Some(updated) = follow_up {
                    self.send_changeset_summary(chat_id, &updated).await;
                }
            }
            Err(error) if error.http_status() == Some(401) => {
                answer(TOKEN_REFUSED.to_owned()).await;
            }
            Err(error) => answer(explain(&error)).await,
        }
    }
}

/// Why an answer did not come.
enum AnswerError {
    /// The service failed or refused.
    Service(CliError),
    /// The bot's own model failed.
    Model(LlmError),
}

/// Runs Mnemosyne's tools over MCP, with the bot's token.
struct McpTools<'a> {
    client: &'a MnemosyneRestClient,
}

impl ToolRunner for McpTools<'_> {
    fn run<'a>(&'a self, name: &'a str, input: serde_json::Value) -> ToolFuture<'a> {
        Box::pin(async move {
            match self.client.mcp_call_tool(name, input).await {
                Ok(outcome) => outcome,
                Err(error) => Err(explain(&error)),
            }
        })
    }
}

/// The answer of the bot's own model, using Mnemosyne's tools.
async fn answer_with(
    client: &MnemosyneRestClient,
    model: &dyn ChatModel,
    instructions: Option<String>,
    turns: &[CliConverseTurn],
) -> Result<String, AnswerError> {
    let context = assistant_context(client, instructions)
        .await
        .map_err(AnswerError::Service)?;
    let tools = assistant_tools(&client.mcp_tools().await.map_err(AnswerError::Service)?);
    run_assistant(
        model,
        &context,
        conversation_of(turns),
        tools,
        &McpTools { client },
    )
    .await
    .map(|answer| answer.reply)
    .map_err(AnswerError::Model)
}

/// Who the owner is, their time and the entry types, from the service.
/// The bot's own instructions win over the service's assistant ones.
async fn assistant_context(
    client: &MnemosyneRestClient,
    instructions: Option<String>,
) -> Result<AssistantContext, CliError> {
    let session = client.session().await?;
    let overview = client.admin_overview().await.ok();
    let owner_names = overview
        .as_ref()
        .and_then(|overview| {
            overview["settings"]["owner_names"].as_array().map(|names| {
                names
                    .iter()
                    .filter_map(|name| name.as_str().map(str::to_owned))
                    .collect()
            })
        })
        .unwrap_or_default();
    let instructions = instructions.or_else(|| {
        overview.as_ref().and_then(|overview| {
            overview["settings"]["instructions"]["assistant"]
                .as_str()
                .map(str::to_owned)
        })
    });
    let timezone = client
        .notification_preferences()
        .await
        .ok()
        .and_then(|preferences| {
            preferences
                .preference
                .timezone
                .parse::<chrono_tz::Tz>()
                .ok()
        })
        .unwrap_or(chrono_tz::Tz::UTC);
    let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_owned();
    Ok(AssistantContext {
        owner_names,
        instructions,
        now: chrono::Utc::now()
            .with_timezone(&timezone)
            .format("%A %Y-%m-%d %H:%M")
            .to_string(),
        timezone: timezone.to_string(),
        entry_types: session
            .entry_types
            .iter()
            .map(|entry_type| PromptEntryType {
                name: text(&entry_type["name"]),
                folder: text(&entry_type["folder"]),
                description: text(&entry_type["description"]),
            })
            .collect(),
    })
}

/// The chat's turns as model messages: turns of one speaker in a row are
/// joined, and the conversation starts with the owner.
fn conversation_of(turns: &[CliConverseTurn]) -> Vec<ConversationMessage> {
    let mut joined: Vec<(bool, String)> = Vec::new();
    for turn in turns {
        let from_owner = turn.role == "user";
        match joined.last_mut() {
            Some((owner, text)) if *owner == from_owner => {
                text.push_str("\n\n");
                text.push_str(&turn.text);
            }
            None if !from_owner => {}
            _ => joined.push((from_owner, turn.text.clone())),
        }
    }
    joined
        .into_iter()
        .map(|(from_owner, text)| {
            if from_owner {
                ConversationMessage::User(text)
            } else {
                ConversationMessage::Assistant {
                    text,
                    tool_calls: Vec::new(),
                }
            }
        })
        .collect()
}

/// What a chat hears when the service no longer takes the bot's token: the
/// owner token was replaced.
const TOKEN_REFUSED: &str = "Mnemosyne no longer accepts the bot's token (the owner token was \
probably replaced). Sign in on the bot's page with the new one.";

/// What a chat hears before the owner has signed in on the bot's page.
const NOT_CONNECTED: &str =
    "The bot is not connected to Mnemosyne yet: sign in on the bot's page with the owner token.";

/// Why a Telegram token was not taken.
#[derive(Debug, thiserror::Error)]
pub enum SetTokenError {
    #[error("{0}")]
    Telegram(#[from] TelegramError),

    #[error("{0}")]
    State(#[from] StateError),
}

/// `/command@botname rest` becomes (`command`, `rest`); plain text has no command.
fn split_command(text: &str) -> (Option<&str>, &str) {
    let Some(rest) = text.strip_prefix('/') else {
        return (None, text);
    };
    let (word, argument) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let command = word.split('@').next().unwrap_or(word);
    (Some(command), argument.trim())
}

/// A user-facing sentence for a failed call to the service.
fn explain(error: &CliError) -> String {
    match error {
        CliError::HttpStatus { message, .. } => format!("The service said: {message}"),
        CliError::Transport(_) => {
            "I cannot reach the service right now. Try again later.".to_owned()
        }
        other => other.to_string(),
    }
}

/// Splits a long answer into messages Telegram accepts, at line breaks
/// where it can.
fn split_message(text: &str, limit: usize) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    for line in text.split_inclusive('\n') {
        if current.chars().count() + line.chars().count() > limit && !current.is_empty() {
            parts.push(std::mem::take(&mut current).trim_end().to_owned());
        }
        if line.chars().count() > limit {
            let characters: Vec<char> = line.chars().collect();
            for piece in characters.chunks(limit) {
                parts.push(piece.iter().collect::<String>().trim_end().to_owned());
            }
        } else {
            current.push_str(line);
        }
    }
    if !current.trim().is_empty() {
        parts.push(current.trim_end().to_owned());
    }
    parts.retain(|part| !part.is_empty());
    parts
}

fn clip(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let kept: String = text.chars().take(limit).collect();
    format!("{kept}…")
}

/// The file in a message, and the name to send it under: voice notes have
/// none, so they are named after the message.
fn attached_file(message: &Message) -> Option<(&TelegramFile, String)> {
    if let Some(voice) = &message.voice {
        return Some((voice, format!("voice-{}.oga", message.message_id)));
    }
    let file = message.audio.as_ref().or(message.document.as_ref())?;
    let name = file
        .file_name
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| format!("file-{}", message.message_id));
    Some((file, name))
}

#[cfg(test)]
mod tests {
    use super::{clip, split_command, split_message};

    #[test]
    fn long_answers_split_at_line_breaks() {
        assert_eq!(split_message("short", 10), ["short"]);
        assert_eq!(
            split_message("first line\nsecond line\nthird", 12),
            ["first line", "second line", "third"]
        );
        assert_eq!(split_message("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert!(split_message("  \n", 10).is_empty());
    }

    #[test]
    fn commands_split_from_their_arguments_and_bot_names() {
        assert_eq!(split_command("/link ABCD"), (Some("link"), "ABCD"));
        assert_eq!(
            split_command("/changesets@my_bot"),
            (Some("changesets"), "")
        );
        assert_eq!(
            split_command("/search  two words "),
            (Some("search"), "two words")
        );
        assert_eq!(
            split_command("buy milk /not a command"),
            (None, "buy milk /not a command")
        );
    }

    #[test]
    fn long_text_is_clipped_on_characters() {
        assert_eq!(clip("short", 10), "short");
        assert_eq!(clip("ééééé", 3), "ééé…");
    }
}
