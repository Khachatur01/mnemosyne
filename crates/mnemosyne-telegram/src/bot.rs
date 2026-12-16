//! What the bot does with a Telegram update: the commands of a linked chat,
//! conversation with the service's assistant for plain messages, button
//! presses, and reminders pushed by the service. A linked chat holds the
//! owner token; a chat that is not linked reaches nothing.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mnemosyne_cli::{
    CliCommitmentsFilter, CliCompleteCommitmentRequest, CliConverseTurn, CliError,
    CliIngestRequest, CliPage, CliReviewDecision, CliReviewInboxRequest, CliSearchRequest,
    CliSourceFormat, MnemosyneRestClient,
};

use crate::api::{Button, CallbackQuery, Message, TelegramApi, TelegramError, Update};
use crate::state::{BotState, LinkedChat, PendingAction, PendingIngest, StateError};

/// Telegram refuses messages over 4096 characters.
const MAX_MESSAGE_CHARS: usize = 3500;
const EXCERPT_CHARS: usize = 600;
const ITEMS_PER_LIST: usize = 5;
const CALLBACK_PREFIX: &str = "a:";
/// Turns of a conversation the assistant is sent; older ones are dropped.
const CONVERSATION_TURNS: usize = 30;
/// A conversation left alone this long starts over.
const CONVERSATION_IDLE: Duration = Duration::from_secs(6 * 60 * 60);
/// Telegram shows "typing…" for about five seconds.
const TYPING_REFRESH: Duration = Duration::from_secs(4);

const HELP: &str = "I keep your notes and reminders in Mnemosyne.\n\
\n\
Link this chat first: make a code in the web app or with `mnemosyne-cli link`, then send\n\
/link CODE\n\
\n\
After that, just talk to me: ask about your people, projects and plans, tell me what \
to remember, ask me to remind you of something or to go through your inbox.\n\
\n\
• /new — start a new conversation\n\
• /capture TEXT — extract entries from a note, without conversation\n\
• /inbox — review what was captured\n\
• /tasks — open commitments\n\
• /search WORDS — find entries\n\
• /status — whether this chat is linked and reminders are on\n\
• /unlink — disconnect this chat";

#[derive(Debug, thiserror::Error)]
pub enum PushError {
    #[error("no chat is linked yet")]
    NotLinked,

    #[error("{0}")]
    Telegram(#[from] TelegramError),

    #[error("{0}")]
    State(#[from] StateError),
}

/// A reminder as the service's webhook channel posts it; only what the bot
/// needs is read.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct PushedReminder {
    pub event: PushedEvent,
    pub message: String,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct PushedEvent {
    #[serde(default)]
    pub event_id: String,
    /// `upcoming`, `due_today`, `overdue` (a commitment), `scheduled` or `manual`.
    #[serde(default)]
    pub kind: String,
    /// The entry it is about, when it is about one.
    #[serde(default)]
    pub entry_path: Option<String>,
}

impl PushedEvent {
    fn is_commitment(&self) -> bool {
        matches!(self.kind.as_str(), "upcoming" | "due_today" | "overdue")
    }
}

/// What a chat has said to the assistant lately. Kept in memory only: a
/// restart starts every conversation over.
struct Conversation {
    turns: Vec<CliConverseTurn>,
    last_used: Instant,
}

pub struct Bot {
    telegram: Arc<dyn TelegramApi>,
    state: Arc<BotState>,
    server_url: String,
    conversations: Mutex<HashMap<i64, Conversation>>,
}

impl Bot {
    pub fn new(
        telegram: Arc<dyn TelegramApi>,
        state: Arc<BotState>,
        server_url: impl Into<String>,
    ) -> Self {
        Self {
            telegram,
            state,
            server_url: server_url.into(),
            conversations: Mutex::new(HashMap::new()),
        }
    }

    /// Reads Telegram's new updates once and handles them; returns how many.
    pub async fn poll_once(&self, timeout_seconds: u64) -> Result<usize, TelegramError> {
        let updates = self
            .telegram
            .get_updates(self.state.next_update_id(), timeout_seconds)
            .await?;
        for update in &updates {
            self.handle_update(update).await;
            if let Err(error) = self.state.set_next_update_id(update.update_id + 1) {
                eprintln!("mnemosyne-telegram: {error}");
            }
        }
        self.report_finished_ingests().await;
        Ok(updates.len())
    }

    /// Whether some chat waits for a message to be read; the bot then
    /// polls briefly so it can answer soon after.
    pub fn waits_for_ingests(&self) -> bool {
        !self.state.pending_ingests().is_empty()
    }

    /// Tells each chat what was found in messages read in the background.
    async fn report_finished_ingests(&self) {
        for pending in self.state.pending_ingests() {
            let Some(chat) = self.state.chat(pending.chat_id) else {
                let _ = self.state.forget_pending_ingest(&pending.job_id);
                continue;
            };
            let Ok(client) = self.client_of(&chat) else {
                continue;
            };
            let job = match client.ingest_job(&pending.job_id).await {
                Ok(job) if job.is_finished() => job,
                Ok(_) => continue,
                Err(error) if matches!(error.http_status(), Some(401 | 404)) => {
                    let _ = self.state.forget_pending_ingest(&pending.job_id);
                    continue;
                }
                Err(error) => {
                    eprintln!("mnemosyne-telegram: {error}");
                    continue;
                }
            };
            let answer = match (&job.report, &job.error, job.state.as_str()) {
                (Some(report), _, _) if report.already_ingested => "Already captured.".to_owned(),
                (Some(report), _, _) if report.proposed.is_empty() => format!(
                    "Nothing new to keep from that ({} already known, {} set aside).",
                    report.duplicates.len(),
                    report.rejected.len()
                ),
                (Some(report), _, _) => {
                    let titles: Vec<String> = report
                        .proposed
                        .iter()
                        .map(|proposal| format!("• {} ({})", proposal.title, proposal.entry_type))
                        .collect();
                    format!(
                        "Captured for review:\n{}\nSee them with /inbox.",
                        titles.join("\n")
                    )
                }
                (None, Some(error), _) => format!("Could not read that: {error}"),
                (None, None, state) => format!("Reading stopped ({state})."),
            };
            self.reply(pending.chat_id, &answer).await;
            if let Err(error) = self.state.forget_pending_ingest(&pending.job_id) {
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

    /// Sends a reminder to every linked chat (they all belong to the one
    /// owner), with buttons: a commitment can be completed, any other
    /// reminder marked done, and every reminder snoozed for ten minutes.
    pub async fn send_reminder(&self, reminder: &PushedReminder) -> Result<usize, PushError> {
        let event = &reminder.event;
        let chats = self.state.linked_chats();
        if chats.is_empty() {
            return Err(PushError::NotLinked);
        }
        for chat_id in &chats {
            let mut buttons = Vec::new();
            let finish = match &event.entry_path {
                Some(path) if event.is_commitment() => {
                    Some(("Complete", PendingAction::Complete { path: path.clone() }))
                }
                _ if !event.event_id.is_empty() => Some((
                    "Done",
                    PendingAction::Dismiss {
                        event_id: event.event_id.clone(),
                    },
                )),
                _ => None,
            };
            if let Some((label, action)) = finish {
                let id = self.state.remember_action(*chat_id, action)?;
                buttons.push(Button {
                    label: label.to_owned(),
                    data: format!("{CALLBACK_PREFIX}{id}"),
                });
            }
            if !event.event_id.is_empty() {
                let id = self.state.remember_action(
                    *chat_id,
                    PendingAction::Snooze {
                        event_id: event.event_id.clone(),
                    },
                )?;
                buttons.push(Button {
                    label: "Snooze 10 min".to_owned(),
                    data: format!("{CALLBACK_PREFIX}{id}"),
                });
            }
            self.telegram
                .send_message(
                    *chat_id,
                    &clip(&reminder.message, MAX_MESSAGE_CHARS),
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
        if let Err(error) = self
            .telegram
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
        let Some(text) = message
            .text
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        else {
            self.reply(chat_id, "I can only read text messages.").await;
            return;
        };
        let (command, argument) = split_command(text);
        match command {
            Some("start" | "help") => self.reply(chat_id, HELP).await,
            Some("link") => self.link(chat_id, argument).await,
            Some(_) if self.state.chat(chat_id).is_none() => {
                self.reply_not_linked(chat_id).await;
            }
            Some("unlink") => self.unlink(chat_id).await,
            Some("status" | "whoami") => self.status(chat_id).await,
            Some("inbox") => self.inbox(chat_id).await,
            Some("tasks" | "commitments") => self.tasks(chat_id).await,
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
            "This chat is not linked yet. Make a code in the web app or with \
             `mnemosyne-cli link`, then send /link CODE.",
        )
        .await;
    }

    async fn link(&self, chat_id: i64, argument: &str) {
        if argument.is_empty() {
            self.reply(
                chat_id,
                "Send /link followed by the code, like /link ABCD-EFGH-2345.",
            )
            .await;
            return;
        }
        let label = format!("telegram {chat_id}");
        let linked =
            match MnemosyneRestClient::redeem_link_code(&self.server_url, argument, Some(&label))
                .await
            {
                Ok(linked) => linked,
                Err(error) => {
                    let text = match error.http_status() {
                        Some(400) => "That does not look like a link code (XXXX-XXXX-XXXX).",
                        Some(404) => "That code is unknown, used or expired. Make a new one.",
                        Some(429) => "Too many wrong codes. Wait a few minutes and try again.",
                        _ => &explain(&error),
                    };
                    self.reply(chat_id, text).await;
                    return;
                }
            };
        // Linking again replaces the earlier link; the token is the owner's
        // either way, so there is nothing to give back.
        if let Err(error) = self.state.link(chat_id, LinkedChat::new(linked.token)) {
            self.reply(chat_id, &format!("I could not save the link: {error}"))
                .await;
            return;
        }
        self.reply(chat_id, "Linked. Talk to me about anything, or see /help.")
            .await;
    }

    /// Forgets the chat's token. The service has nothing to undo: the token
    /// is the owner's own, which only the owner can change.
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

    fn client_of(&self, chat: &LinkedChat) -> Result<MnemosyneRestClient, CliError> {
        MnemosyneRestClient::new(&self.server_url, &chat.token)
    }

    /// Tells the owner what went wrong; a refused token ends the link.
    async fn report_failure(&self, chat_id: i64, error: &CliError) {
        if error.http_status() == Some(401) {
            let _ = self.state.unlink(chat_id);
            self.reply(chat_id, TOKEN_REFUSED).await;
        } else {
            self.reply(chat_id, &explain(error)).await;
        }
    }

    /// Asks the service whether the chat's token still works and whether it
    /// can send reminders.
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
                let reminders = if session.reminders_available {
                    "Reminders are on: they arrive here when a channel points at this bot."
                } else {
                    "Reminders are off at the service."
                };
                self.reply(
                    chat_id,
                    &format!("This chat is linked to Mnemosyne.\n{reminders}"),
                )
                .await;
            }
            Err(error) => self.report_failure(chat_id, &error).await,
        }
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
        let telegram = self.telegram.clone();
        let typing = tokio::spawn(async move {
            loop {
                let _ = telegram.send_typing(chat_id).await;
                tokio::time::sleep(TYPING_REFRESH).await;
            }
        });
        let answer = client.converse(&turns).await;
        typing.abort();
        match answer {
            Ok(answer) => {
                turns.push(CliConverseTurn::assistant(answer.reply.clone()));
                self.keep_conversation(chat_id, turns);
                for part in split_message(&answer.reply, MAX_MESSAGE_CHARS) {
                    self.reply(chat_id, &part).await;
                }
            }
            Err(error) if matches!(error.http_status(), Some(502..=504)) => {
                self.reply(
                    chat_id,
                    &format!(
                        "{}\nThe assistant's model is not available. /capture TEXT still saves a note for later.",
                        explain(&error)
                    ),
                )
                .await;
            }
            Err(error) => self.report_failure(chat_id, &error).await,
        }
    }

    /// The chat's recent turns; none when it has been idle too long.
    fn conversation(&self, chat_id: i64) -> Vec<CliConverseTurn> {
        let conversations = self.conversations.lock().expect("conversations lock");
        conversations
            .get(&chat_id)
            .filter(|conversation| conversation.last_used.elapsed() < CONVERSATION_IDLE)
            .map(|conversation| conversation.turns.clone())
            .unwrap_or_default()
    }

    fn keep_conversation(&self, chat_id: i64, mut turns: Vec<CliConverseTurn>) {
        if turns.len() > CONVERSATION_TURNS {
            turns.drain(..turns.len() - CONVERSATION_TURNS);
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
        let request = CliIngestRequest {
            source_kind: "telegram".to_owned(),
            source_reference: format!("chat-{chat_id}/message-{}", message.message_id),
            format: CliSourceFormat::Text,
            content: text.to_owned(),
            captured_at: None,
            owner_names: Vec::new(),
            force: false,
        };
        let job = match client.ingest(&request).await {
            Ok(job) => job,
            Err(error) => return self.report_failure(chat_id, &error).await,
        };
        if let Err(error) = self.state.add_pending_ingest(PendingIngest {
            chat_id,
            job_id: job.job_id.clone(),
        }) {
            eprintln!("mnemosyne-telegram: {error}");
        }
        self.reply(chat_id, "Reading it; I will tell you here what I find.")
            .await;
    }

    async fn inbox(&self, chat_id: i64) {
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
        let listing = match client.list_inbox(page).await {
            Ok(listing) => listing,
            Err(error) => return self.report_failure(chat_id, &error).await,
        };
        if listing.items.is_empty() {
            return self.reply(chat_id, "Nothing waits for review.").await;
        }
        for item in &listing.items {
            let accept = self.remember(
                chat_id,
                PendingAction::Accept {
                    inbox_path: item.path.clone(),
                },
            );
            let reject = self.remember(
                chat_id,
                PendingAction::Reject {
                    inbox_path: item.path.clone(),
                },
            );
            let (Some(accept), Some(reject)) = (accept, reject) else {
                return self.reply(chat_id, "I could not save the buttons.").await;
            };
            let title = item.title.as_deref().unwrap_or(&item.path);
            let text = format!(
                "{title} ({})\n\n{}",
                item.entry_type,
                clip(&item.body, EXCERPT_CHARS)
            );
            self.reply_with(
                chat_id,
                &text,
                &[
                    Button {
                        label: "Accept".to_owned(),
                        data: format!("{CALLBACK_PREFIX}{accept}"),
                    },
                    Button {
                        label: "Reject".to_owned(),
                        data: format!("{CALLBACK_PREFIX}{reject}"),
                    },
                ],
            )
            .await;
        }
    }

    async fn tasks(&self, chat_id: i64) {
        let Some(chat) = self.state.chat(chat_id) else {
            return self.reply_not_linked(chat_id).await;
        };
        let client = match self.client_of(&chat) {
            Ok(client) => client,
            Err(error) => return self.report_failure(chat_id, &error).await,
        };
        let filter = CliCommitmentsFilter {
            page: CliPage {
                limit: Some(10),
                offset: None,
            },
            ..CliCommitmentsFilter::default()
        };
        let listing = match client.list_commitments(filter).await {
            Ok(listing) => listing,
            Err(error) => return self.report_failure(chat_id, &error).await,
        };
        if listing.commitments.is_empty() {
            return self.reply(chat_id, "No open commitments.").await;
        }
        for commitment in &listing.commitments {
            let title = commitment.title.as_deref().unwrap_or(&commitment.path);
            let due = commitment
                .due
                .map(|due| format!(" — due {due}"))
                .unwrap_or_default();
            let text = format!("{title}{due}");
            let buttons: Vec<Button> = match self.remember(
                chat_id,
                PendingAction::Complete {
                    path: commitment.path.clone(),
                },
            ) {
                Some(id) => vec![Button {
                    label: "Done".to_owned(),
                    data: format!("{CALLBACK_PREFIX}{id}"),
                }],
                None => Vec::new(),
            };
            self.reply_with(chat_id, &text, &buttons).await;
        }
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
            include_inbox: false,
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
                            hit.title.as_deref().unwrap_or(&hit.path),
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
            if let Err(error) = self.telegram.answer_callback(&query.id, &text).await {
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
        let outcome = match &action {
            PendingAction::Accept { inbox_path } => {
                review(&client, inbox_path, CliReviewDecision::Accept)
                    .await
                    .map(|path| format!("Accepted as {path}."))
            }
            PendingAction::Reject { inbox_path } => {
                review(&client, inbox_path, CliReviewDecision::Reject)
                    .await
                    .map(|_| "Rejected.".to_owned())
            }
            PendingAction::Complete { path } => complete(&client, path)
                .await
                .map(|()| "Marked done.".to_owned()),
            PendingAction::Snooze { event_id } => client
                .snooze_reminder(event_id, None)
                .await
                .map(|_| "Snoozed for 10 minutes.".to_owned()),
            PendingAction::Dismiss { event_id } => client
                .reminder_done(event_id)
                .await
                .map(|_| "Done.".to_owned()),
        };
        match outcome {
            Ok(text) => {
                if let Err(error) = self.state.forget_action(chat_id, id) {
                    eprintln!("mnemosyne-telegram: {error}");
                }
                answer(text).await;
            }
            Err(error) if error.http_status() == Some(401) => {
                let _ = self.state.unlink(chat_id);
                answer(TOKEN_REFUSED.to_owned()).await;
            }
            Err(error) => answer(explain(&error)).await,
        }
    }
}

/// What a chat hears when the service no longer takes its token: the owner
/// token was replaced, so the chat needs a new code.
const TOKEN_REFUSED: &str =
    "The service no longer accepts this chat's link. Make a new code and send /link CODE.";

async fn review(
    client: &MnemosyneRestClient,
    inbox_path: &str,
    decision: CliReviewDecision,
) -> Result<String, CliError> {
    let request = CliReviewInboxRequest {
        inbox_path: inbox_path.to_owned(),
        decision,
        destination_path: None,
        title: None,
        body: None,
        entry_type: None,
        stale_after: None,
        merge_into: None,
    };
    Ok(client.review_inbox(&request).await?.final_path)
}

async fn complete(client: &MnemosyneRestClient, path: &str) -> Result<(), CliError> {
    client
        .complete_commitment(&CliCompleteCommitmentRequest {
            path: path.to_owned(),
            completed_on: None,
            reopen: false,
        })
        .await
        .map(|_| ())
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
        assert_eq!(split_command("/inbox@my_bot"), (Some("inbox"), ""));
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
