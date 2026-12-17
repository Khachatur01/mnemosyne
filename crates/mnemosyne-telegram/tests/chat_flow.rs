//! The bot against a real `mnemosyne-server` (and its webhook channel), with
//! a recording stand-in for Telegram: its own page's API, pairing, capture,
//! conversation, review, deadlines and other reminders (`/reminders`; the
//! seeded entries' old `due` fields become deadlines when the server
//! starts), reminders pushed by the service to
//! every paired chat, and unlinking.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use chrono::{TimeZone, Utc};
use mnemosyne_cli::{CliNotificationPreferenceUpdate, MnemosyneRestClient};
use mnemosyne_llm::{
    HashingEmbedder, ModelRouter, ScriptedChatModel, ScriptedReaderAndJudge, ScriptedTranscriber,
};
use mnemosyne_notify::{ChannelConfig, ChannelKind, DeliveryChannel, NotifyConfig, WebhookChannel};
use mnemosyne_okf::{Document, Frontmatter};
use mnemosyne_server::{MnemosyneService, ServerConfig, build_router};
use mnemosyne_store::{Committer, EntryPath, Vault};
use mnemosyne_telegram::api::{
    Button, CallbackQuery, Chat, Message, TelegramApi, TelegramError, TelegramFile, TelegramFuture,
    Update,
};
use mnemosyne_telegram::{Bot, BotState, TelegramConnector, manage_router, push_router};
use serde_json::json;
use serde_yaml_ng::Value as YamlValue;
use tokio::net::TcpListener;

const OWNER_TOKEN: &str = "mem_owner_bot_secret_00000001";
const PUSH_SECRET: &str = "push-secret-for-the-bot-tests";
const OWNER_CHAT: i64 = 100;
/// A second chat of the same owner (a phone and a laptop, say).
const SECOND_CHAT: i64 = 101;

#[derive(Debug, Clone)]
struct Sent {
    chat_id: i64,
    text: String,
    buttons: Vec<Button>,
}

/// Telegram, as far as the bot can tell: updates come from a queue and
/// everything the bot says is recorded.
#[derive(Default)]
struct FakeTelegram {
    updates: Mutex<VecDeque<Update>>,
    sent: Mutex<Vec<Sent>>,
    answers: Mutex<Vec<String>>,
    next_update_id: Mutex<i64>,
    files: Mutex<std::collections::HashMap<String, Vec<u8>>>,
}

/// A message with only text.
fn text_message(message_id: i64, chat: Chat, text: Option<&str>) -> Message {
    Message {
        message_id,
        chat,
        text: text.map(str::to_owned),
        voice: None,
        audio: None,
        document: None,
        caption: None,
    }
}

impl FakeTelegram {
    fn push_message(&self, chat_id: i64, kind: &str, text: &str) {
        let update_id = self.next_id();
        self.updates.lock().unwrap().push_back(Update {
            update_id,
            message: Some(text_message(
                update_id,
                Chat {
                    id: chat_id,
                    kind: kind.to_owned(),
                    username: Some("owner".to_owned()),
                    first_name: None,
                },
                Some(text),
            )),
            callback_query: None,
        });
    }

    fn press(&self, chat_id: i64, data: &str) {
        let update_id = self.next_id();
        self.updates.lock().unwrap().push_back(Update {
            update_id,
            message: None,
            callback_query: Some(CallbackQuery {
                id: format!("cb-{update_id}"),
                data: Some(data.to_owned()),
                message: Some(text_message(
                    1,
                    Chat {
                        id: chat_id,
                        kind: "private".to_owned(),
                        username: None,
                        first_name: None,
                    },
                    None,
                )),
            }),
        });
    }

    /// A voice message (`voice`) or a file (`document`) in a private chat.
    fn push_file(&self, chat_id: i64, kind: &str, file: TelegramFile, bytes: &[u8]) {
        let update_id = self.next_id();
        self.files
            .lock()
            .unwrap()
            .insert(file.file_id.clone(), bytes.to_vec());
        let mut message = text_message(
            update_id,
            Chat {
                id: chat_id,
                kind: "private".to_owned(),
                username: Some("owner".to_owned()),
                first_name: None,
            },
            None,
        );
        match kind {
            "voice" => message.voice = Some(file),
            _ => message.document = Some(file),
        }
        self.updates.lock().unwrap().push_back(Update {
            update_id,
            message: Some(message),
            callback_query: None,
        });
    }

    fn next_id(&self) -> i64 {
        let mut next = self.next_update_id.lock().unwrap();
        *next += 1;
        *next
    }

    fn sent(&self) -> Vec<Sent> {
        self.sent.lock().unwrap().clone()
    }

    fn take_sent(&self) -> Vec<Sent> {
        std::mem::take(&mut *self.sent.lock().unwrap())
    }

    fn take_answers(&self) -> Vec<String> {
        std::mem::take(&mut *self.answers.lock().unwrap())
    }
}

impl TelegramApi for FakeTelegram {
    fn get_updates(&self, offset: i64, _timeout_seconds: u64) -> TelegramFuture<'_, Vec<Update>> {
        Box::pin(async move {
            let mut queue = self.updates.lock().unwrap();
            queue.retain(|update| update.update_id >= offset);
            Ok(queue.drain(..).collect())
        })
    }

    fn send_message<'a>(
        &'a self,
        chat_id: i64,
        text: &'a str,
        buttons: &'a [Button],
    ) -> TelegramFuture<'a, ()> {
        Box::pin(async move {
            self.sent.lock().unwrap().push(Sent {
                chat_id,
                text: text.to_owned(),
                buttons: buttons.to_vec(),
            });
            Ok::<(), TelegramError>(())
        })
    }

    fn download_file<'a>(&'a self, file_id: &'a str) -> TelegramFuture<'a, Vec<u8>> {
        Box::pin(async move {
            self.files
                .lock()
                .unwrap()
                .get(file_id)
                .cloned()
                .ok_or_else(|| TelegramError::Api("no such file".to_owned()))
        })
    }

    fn answer_callback<'a>(
        &'a self,
        _callback_id: &'a str,
        text: &'a str,
    ) -> TelegramFuture<'a, ()> {
        Box::pin(async move {
            self.answers.lock().unwrap().push(text.to_owned());
            Ok::<(), TelegramError>(())
        })
    }
}

struct Harness {
    server_url: String,
    push_url: String,
    service: Arc<MnemosyneService>,
    telegram: Arc<FakeTelegram>,
    bot: Arc<Bot>,
    state: Arc<BotState>,
    extractor: Arc<ScriptedChatModel>,
    agent: Arc<ScriptedChatModel>,
    transcriber: Arc<ScriptedTranscriber>,
    _directory: tempfile::TempDir,
}

/// An entry as earlier builds wrote commitments: with `due` on it.
fn commitment(title: &str, due: &str) -> Document {
    let mut frontmatter = Frontmatter::new("commitment");
    frontmatter.title = Some(title.to_owned());
    frontmatter.status = Some("active".to_owned());
    frontmatter
        .extra
        .insert("due".to_owned(), YamlValue::String(due.to_owned()));
    Document::new(frontmatter, format!("{title}.\n"))
}

impl Harness {
    async fn start() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let vault_path = root.join("vault");
        let repository = Vault::init_or_open(&vault_path, Committer::default()).unwrap();
        for (path, document) in [
            (
                "commitments/taxes.md",
                commitment("File taxes", "2027-03-10"),
            ),
            (
                "commitments/visa.md",
                commitment("Renew visa", "2027-03-12"),
            ),
        ] {
            repository
                .write(&EntryPath::new(path).unwrap(), &document, "seed")
                .unwrap();
        }

        // Both servers need the other's address, so bind first, serve after.
        let server_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server_url = format!("http://{}", server_listener.local_addr().unwrap());
        let push_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let push_url = format!("http://{}", push_listener.local_addr().unwrap());

        let config = ServerConfig {
            listen_addr: "127.0.0.1:0".parse().unwrap(),
            index_db_path: root.join("state/index.turso"),
            vault_path: Some(vault_path),
            raw_archive_path: Some(root.join("raw")),
            owner_token: Some(OWNER_TOKEN.to_owned()),
            owner_names: Vec::new(),
            committer_name: "memory-test".to_owned(),
            committer_email: "memory-test@localhost".to_owned(),
            llm: Default::default(),
            ingest: Default::default(),
            notify: NotifyConfig {
                db_path: Some(root.join("state/notify.turso")),
                channels: vec![ChannelConfig {
                    name: "telegram".to_owned(),
                    kind: ChannelKind::Webhook,
                    url: Some(format!("{push_url}/reminders")),
                    bearer_token_env: None,
                    bearer_token_file: None,
                    bearer_token: None,
                    timeout_seconds: 5,
                }],
                ..NotifyConfig::default()
            },
        };
        let extractor = Arc::new(ScriptedChatModel::new("scripted", []));
        let agent = Arc::new(ScriptedChatModel::new("agent", []));
        let router = ModelRouter::default()
            .with_agent_model(agent.clone())
            .with_chat_model(Arc::new(ScriptedReaderAndJudge::new(
                extractor.clone(),
                Arc::new(ScriptedChatModel::new("judge", [])),
            )))
            .with_embedder(Arc::new(HashingEmbedder::new(512)));
        let transcriber = Arc::new(ScriptedTranscriber::default());
        let router = router.with_transcriber(transcriber.clone());
        // Secrets reach a real server through the admin API (sealed); the test
        // builds the same webhook channel directly.
        let webhook: Arc<dyn DeliveryChannel> = Arc::new(
            WebhookChannel::new(
                "telegram",
                format!("{push_url}/reminders"),
                Some(PUSH_SECRET.to_owned()),
                std::time::Duration::from_secs(5),
            )
            .unwrap(),
        );
        let service = Arc::new(
            MnemosyneService::from_config_with_channels(
                &config,
                router,
                std::collections::BTreeMap::from([("telegram".to_owned(), webhook)]),
            )
            .await
            .unwrap(),
        );
        let app = build_router(service.clone());
        tokio::spawn(async move { axum::serve(server_listener, app).await.unwrap() });

        let telegram = Arc::new(FakeTelegram::default());
        let state = Arc::new(BotState::open(&root.join("bot")).unwrap());
        state
            .set_telegram_token("123:TEST", Some("test_bot".to_owned()))
            .unwrap();
        state.import(None, Some(PUSH_SECRET)).unwrap();
        let fake = telegram.clone();
        let connect: TelegramConnector = Arc::new(move |token: &str| {
            if token == "123:REFUSED" {
                return Err(TelegramError::Api("Unauthorized".to_owned()));
            }
            Ok(fake.clone() as Arc<dyn TelegramApi>)
        });
        let bot = Arc::new(Bot::new(connect, state.clone(), server_url.clone()).unwrap());
        let push_app = manage_router(bot.clone(), format!("{push_url}/reminders"))
            .merge(push_router(bot.clone()));
        tokio::spawn(async move { axum::serve(push_listener, push_app).await.unwrap() });

        Self {
            server_url,
            push_url,
            service,
            telegram,
            bot,
            state,
            extractor,
            agent,
            transcriber,
            _directory: directory,
        }
    }

    fn owner(&self) -> MnemosyneRestClient {
        MnemosyneRestClient::new(&self.server_url, OWNER_TOKEN).unwrap()
    }

    /// The bot's answers to one message.
    async fn say(&self, chat_id: i64, text: &str) -> Vec<Sent> {
        self.telegram.push_message(chat_id, "private", text);
        self.bot.poll_once(0).await.unwrap();
        self.telegram.take_sent()
    }

    /// A call to the bot's own API, with the owner token.
    fn manage(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        reqwest::Client::new()
            .request(method, format!("{}/api/v1/{path}", self.push_url))
            .bearer_auth(OWNER_TOKEN)
    }

    /// Pairs a chat with a code from the bot's page (signing in there,
    /// which gives the bot the owner token).
    async fn link(&self, chat_id: i64) {
        let pairing: serde_json::Value = self
            .manage(reqwest::Method::POST, "pairing-codes")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let code = pairing["code"].as_str().unwrap().to_owned();
        let answers = self.say(chat_id, &format!("/link {code}")).await;
        assert!(answers[0].text.starts_with("Linked."), "{answers:?}");
        assert_eq!(
            self.state.server_token().unwrap().as_deref(),
            Some(OWNER_TOKEN)
        );
    }

    async fn press(&self, chat_id: i64, button: &Button) -> String {
        self.telegram.press(chat_id, &button.data);
        self.bot.poll_once(0).await.unwrap();
        let mut answers = self.telegram.take_answers();
        assert_eq!(answers.len(), 1, "{answers:?}");
        answers.remove(0)
    }
}

#[tokio::test]
async fn strangers_get_instructions_and_only_private_chats_are_served() {
    let harness = Harness::start().await;

    let answers = harness.say(200, "/start").await;
    assert!(answers[0].text.contains("/link CODE"), "{answers:?}");
    let answers = harness.say(200, "remember the milk").await;
    assert!(answers[0].text.contains("not linked"), "{answers:?}");
    let answers = harness.say(200, "/inbox").await;
    assert!(answers[0].text.contains("not linked"), "{answers:?}");

    let answers = harness.say(200, "/link 0000-0000-0000").await;
    assert!(
        answers[0].text.contains("unknown, used or expired"),
        "{answers:?}"
    );
    for _ in 0..4 {
        let answers = harness.say(200, "/link nonsense").await;
        assert!(answers[0].text.contains("unknown"), "{answers:?}");
    }
    let (code, _) = harness.state.new_pairing_code().unwrap();
    let answers = harness.say(200, &format!("/link {code}")).await;
    assert!(
        answers[0].text.contains("Too many wrong codes"),
        "even a good code waits after five wrong ones: {answers:?}"
    );
    assert!(harness.state.chat(200).is_none());

    // A group would let its members act as the user: ignored, even for /link.
    let (code, _) = harness.state.new_pairing_code().unwrap();
    harness
        .telegram
        .push_message(300, "group", &format!("/link {code}"));
    harness.bot.poll_once(0).await.unwrap();
    assert!(harness.telegram.take_sent().is_empty());
    assert!(harness.state.chat(300).is_none());
}

#[tokio::test]
async fn a_linked_chat_captures_reviews_and_completes() {
    let harness = Harness::start().await;
    harness.link(OWNER_CHAT).await;

    // Capture: a note goes through extraction to the inbox.
    harness.extractor.push_answer(
        json!({ "items": [{
            "entry_type": "preference",
            "title": "Window seat",
            "body": "Prefers a window seat on flights.",
            "attribution": "stated-by-owner",
            "speaker": null,
            "quotes": ["I always want a window seat."],
            "due": null,
            "stale_after": null,
            "confidence": 0.9
        }]})
        .to_string(),
    );
    let answers = harness
        .say(OWNER_CHAT, "/capture I always want a window seat.")
        .await;
    assert!(answers[0].text.starts_with("Reading it"), "{answers:?}");
    // The server's worker reads it; the bot's next pass tells the chat.
    harness.service.process_ingest_queue().await.unwrap();
    harness.bot.poll_once(0).await.unwrap();
    let answers = harness.telegram.take_sent();
    assert!(
        answers[0].text.contains("Captured for review"),
        "{answers:?}"
    );
    assert!(!harness.bot.waits_for_ingests());
    assert!(answers[0].text.contains("Window seat"));
    assert_eq!(
        harness.extractor.requests().len(),
        1,
        "the message went through extraction"
    );

    // Review with buttons.
    let answers = harness.say(OWNER_CHAT, "/inbox").await;
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert!(answers[0].text.contains("Window seat"));
    let labels: Vec<&str> = answers[0]
        .buttons
        .iter()
        .map(|b| b.label.as_str())
        .collect();
    assert_eq!(labels, ["Accept", "Reject"]);
    assert!(
        answers[0]
            .buttons
            .iter()
            .all(|button| button.data.len() <= 64)
    );
    let verdict = harness.press(OWNER_CHAT, &answers[0].buttons[0]).await;
    assert!(verdict.starts_with("Accepted as "), "{verdict}");
    let again = harness.press(OWNER_CHAT, &answers[0].buttons[0]).await;
    assert!(again.contains("expired"), "a button works once: {again}");
    let answers = harness.say(OWNER_CHAT, "/inbox").await;
    assert!(answers[0].text.contains("Nothing waits"), "{answers:?}");

    // Search finds what was accepted.
    let answers = harness.say(OWNER_CHAT, "/search window seat").await;
    assert!(answers[0].text.contains("Window seat"), "{answers:?}");

    // Deadlines (the seeded entries' due dates) with Done and Cancel.
    let answers = harness.say(OWNER_CHAT, "/reminders").await;
    assert_eq!(answers.len(), 2, "{answers:?}");
    let taxes = answers
        .iter()
        .find(|answer| answer.text.contains("File taxes"))
        .unwrap();
    assert!(taxes.text.contains("due 2027-03-10"), "{taxes:?}");
    assert!(taxes.text.contains("commitments/taxes.md"), "{taxes:?}");
    let labels: Vec<&str> = taxes.buttons.iter().map(|b| b.label.as_str()).collect();
    assert_eq!(labels, ["Done", "Cancel"]);
    assert!(taxes.buttons.iter().all(|button| button.data.len() <= 64));
    assert_eq!(harness.press(OWNER_CHAT, &taxes.buttons[0]).await, "Done.");
    let open = harness
        .owner()
        .upcoming_reminders(None, Default::default())
        .await
        .unwrap();
    let open = open["reminders"].as_array().unwrap();
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(open[0]["title"], "Renew visa");
    let visa = answers
        .iter()
        .find(|answer| answer.text.contains("Renew visa"))
        .unwrap();
    assert_eq!(
        harness.press(OWNER_CHAT, &visa.buttons[1]).await,
        "Cancelled."
    );
    let answers = harness.say(OWNER_CHAT, "/reminders").await;
    assert_eq!(answers[0].text, "Nothing to come.", "{answers:?}");

    // The session says the chat is linked and whether reminders work.
    let answers = harness.say(OWNER_CHAT, "/status").await;
    assert!(answers[0].text.contains("is linked"), "{answers:?}");
    assert!(answers[0].text.contains("Reminders are on"), "{answers:?}");
}

#[tokio::test]
async fn plain_messages_are_a_conversation_with_the_assistant() {
    let harness = Harness::start().await;
    harness.link(OWNER_CHAT).await;

    harness.agent.push_turn(
        "",
        vec![mnemosyne_llm::ToolCall {
            id: "c1".to_owned(),
            name: "upcoming_reminders".to_owned(),
            input: json!({}),
        }],
    );
    harness
        .agent
        .push_turn("You have two: file taxes and renew your visa.", vec![]);
    let answers = harness.say(OWNER_CHAT, "What do I have to do?").await;
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_eq!(
        answers[0].text,
        "You have two: file taxes and renew your visa."
    );

    // The next message carries the conversation so far.
    harness.agent.push_turn("Taxes are due 2027-03-10.", vec![]);
    let answers = harness.say(OWNER_CHAT, "Which comes first?").await;
    assert_eq!(answers[0].text, "Taxes are due 2027-03-10.");
    let conversations = harness.agent.conversations();
    let last = conversations.last().unwrap();
    assert_eq!(last.messages.len(), 3, "{:?}", last.messages);
    assert_eq!(
        last.messages[2],
        mnemosyne_llm::ConversationMessage::User("Which comes first?".to_owned())
    );

    // /new starts over; a long answer arrives in several messages.
    let answers = harness.say(OWNER_CHAT, "/new").await;
    assert!(answers[0].text.starts_with("Starting over"), "{answers:?}");
    let long_answer = format!("{}\n{}", "a".repeat(3000), "b".repeat(3000));
    harness.agent.push_turn(long_answer, vec![]);
    let answers = harness.say(OWNER_CHAT, "Tell me everything.").await;
    assert_eq!(answers.len(), 2, "split at the line break");
    assert_eq!(
        harness.agent.conversations().last().unwrap().messages.len(),
        1
    );

    // When the model fails, the chat hears why and how to save a note.
    let answers = harness.say(OWNER_CHAT, "Are you there?").await;
    assert!(answers[0].text.contains("/capture"), "{answers:?}");
}

#[tokio::test]
async fn the_service_pushes_reminders_with_done_and_snooze_buttons() {
    let harness = Harness::start().await;
    harness.link(OWNER_CHAT).await;

    harness
        .owner()
        .update_notification_preferences(&CliNotificationPreferenceUpdate {
            enabled: Some(true),
            channels: Some(vec!["telegram".to_owned()]),
            lead_days: Some(Vec::new()),
            deliver_at: Some("08:00".to_owned()),
            timezone: Some("UTC".to_owned()),
            ..Default::default()
        })
        .await
        .unwrap();

    // The due date of "Renew visa".
    let now = Utc.with_ymd_and_hms(2027, 3, 12, 12, 0, 0).unwrap();
    let report = harness.service.run_reminder_tick(now).await.unwrap();
    assert_eq!(report.delivery.failed, 0, "{report:?}");

    let sent = harness.telegram.take_sent();
    let reminder = sent
        .iter()
        .find(|message| message.text.contains("Renew visa"))
        .unwrap_or_else(|| panic!("no reminder in {sent:?}"));
    assert_eq!(reminder.chat_id, OWNER_CHAT);
    assert!(reminder.text.starts_with("Due today"), "{}", reminder.text);
    assert_eq!(reminder.buttons[0].label, "Done");
    assert_eq!(reminder.buttons[1].label, "Snooze 10 min");
    assert_eq!(
        harness.press(OWNER_CHAT, &reminder.buttons[1]).await,
        "Snoozed for 10 minutes."
    );
    assert_eq!(
        harness.press(OWNER_CHAT, &reminder.buttons[0]).await,
        "Done."
    );
    // Done on a deadline's notice meets the deadline: only taxes (and the
    // snoozed copy) remain.
    let open = harness
        .owner()
        .upcoming_reminders(None, Default::default())
        .await
        .unwrap();
    let deadlines: Vec<&str> = open["reminders"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|reminder| reminder["source"] == "deadline")
        .filter_map(|reminder| reminder["title"].as_str())
        .collect();
    assert_eq!(deadlines, ["File taxes"]);
}

#[tokio::test]
async fn the_reminder_endpoint_checks_its_secret_and_reaches_every_linked_chat() {
    let harness = Harness::start().await;
    let client = reqwest::Client::new();
    let body = json!({
        "event": { "event_id": "ev-1", "kind": "due_today", "entry_path": "commitments/visa.md" },
        "message": "Due today: Renew visa",
    });
    let url = format!("{}/reminders", harness.push_url);

    let refused = client.post(&url).json(&body).send().await.unwrap();
    assert_eq!(refused.status(), 401);
    let refused = client
        .post(&url)
        .bearer_auth("not-the-secret")
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 401);
    let malformed = client
        .post(&url)
        .bearer_auth(PUSH_SECRET)
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(malformed.status(), 400);

    // Nobody linked yet: the service would retry later.
    let unlinked = client
        .post(&url)
        .bearer_auth(PUSH_SECRET)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(unlinked.status(), 404);
    assert!(harness.telegram.sent().is_empty());

    // Every linked chat belongs to the one owner, so each gets the reminder.
    harness.link(OWNER_CHAT).await;
    harness.link(SECOND_CHAT).await;
    let delivered = client
        .post(&url)
        .bearer_auth(PUSH_SECRET)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(delivered.status(), 200);
    let delivered: serde_json::Value = delivered.json().await.unwrap();
    assert_eq!(delivered["delivered_to"], 2);
    let sent = harness.telegram.take_sent();
    let chats: Vec<i64> = sent.iter().map(|message| message.chat_id).collect();
    assert_eq!(chats, [OWNER_CHAT, SECOND_CHAT]);
    assert!(
        sent.iter()
            .all(|message| message.buttons[0].label == "Done")
    );
}

#[tokio::test]
async fn unlinking_forgets_the_chat_and_a_refused_token_is_noticed() {
    let harness = Harness::start().await;
    harness.link(OWNER_CHAT).await;

    let answers = harness.say(OWNER_CHAT, "/unlink").await;
    assert!(answers[0].text.contains("Unlinked"), "{answers:?}");
    assert!(harness.state.chat(OWNER_CHAT).is_none());
    let answers = harness.say(OWNER_CHAT, "/reminders").await;
    assert!(answers[0].text.contains("not linked"), "{answers:?}");

    // A token the service no longer takes (the owner token was replaced):
    // the chat hears how to fix it and stays paired; signing in on the
    // bot's page with the current token mends it.
    harness.link(OWNER_CHAT).await;
    harness
        .state
        .set_server_token("mem_replaced_owner_token_0000002")
        .unwrap();
    let answers = harness.say(OWNER_CHAT, "/reminders").await;
    assert!(answers[0].text.contains("no longer accepts"), "{answers:?}");
    assert!(harness.state.chat(OWNER_CHAT).is_some());
    let status = harness
        .manage(reqwest::Method::GET, "status")
        .send()
        .await
        .unwrap();
    assert_eq!(status.status(), 200);
    let answers = harness.say(OWNER_CHAT, "/reminders").await;
    assert!(
        answers
            .iter()
            .any(|answer| answer.text.contains("File taxes")),
        "{answers:?}"
    );
}

#[tokio::test]
async fn the_bot_page_manages_its_token_chats_settings_and_reminders() {
    let harness = Harness::start().await;
    let http = reqwest::Client::new();
    let api = |path: &str| format!("{}/api/v1/{path}", harness.push_url);

    // The page itself, with a strict policy.
    let page = http
        .get(format!("{}/", harness.push_url))
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), 200);
    assert!(
        page.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("default-src 'self'")
    );
    for asset in ["assets/bot.js", "assets/style.css"] {
        let response = http
            .get(format!("{}/{asset}", harness.push_url))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200, "{asset}");
    }

    // Only the owner token gets in; the first sign-in connects the bot.
    assert_eq!(http.get(api("status")).send().await.unwrap().status(), 401);
    let wrong = http
        .get(api("status"))
        .bearer_auth("mem_wrong")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), 401);
    assert_eq!(harness.state.server_token().unwrap(), None);
    let status: serde_json::Value = harness
        .manage(reqwest::Method::GET, "status")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["server"]["connected"], true, "{status}");
    assert_eq!(status["telegram"]["token_set"], true);
    assert_eq!(status["telegram"]["bot_username"], "test_bot");
    assert_eq!(
        status["reminders"]["push_url"],
        format!("{}/reminders", harness.push_url)
    );

    // The Telegram token: Telegram checks a new one; removing it silences the bot.
    let refused = harness
        .manage(reqwest::Method::PUT, "telegram/token")
        .json(&json!({ "token": "123:REFUSED" }))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 400);
    assert_eq!(
        harness.state.telegram_token().unwrap().as_deref(),
        Some("123:TEST")
    );
    let replaced = harness
        .manage(reqwest::Method::PUT, "telegram/token")
        .json(&json!({ "token": "123:NEW" }))
        .send()
        .await
        .unwrap();
    assert_eq!(replaced.status(), 200);
    assert_eq!(
        harness.state.telegram_token().unwrap().as_deref(),
        Some("123:NEW")
    );

    // Pairing and unpairing chats.
    harness.link(OWNER_CHAT).await;
    let chats: serde_json::Value = harness
        .manage(reqwest::Method::GET, "chats")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(chats["chats"][0]["chat_id"], OWNER_CHAT);
    assert_eq!(chats["chats"][0]["label"], "@owner");
    let path = format!("chats/{OWNER_CHAT}");
    let removed = harness
        .manage(reqwest::Method::DELETE, &path)
        .send()
        .await
        .unwrap();
    assert_eq!(removed.status(), 204);
    let again = harness
        .manage(reqwest::Method::DELETE, &path)
        .send()
        .await
        .unwrap();
    assert_eq!(again.status(), 404);

    // Conversation settings, checked.
    let bad = harness
        .manage(reqwest::Method::PUT, "settings")
        .json(&json!({ "conversation_turns": 1, "idle_hours": 6 }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
    let saved = harness
        .manage(reqwest::Method::PUT, "settings")
        .json(&json!({ "conversation_turns": 10, "idle_hours": 24 }))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), 200);
    assert_eq!(harness.state.settings().conversation_turns, 10);

    // Reminders: the service gets a webhook channel pointing here.
    let connected = harness
        .manage(reqwest::Method::POST, "reminders/connect")
        .send()
        .await
        .unwrap();
    assert_eq!(connected.status(), 200, "{:?}", connected.text().await);
    let preferences = harness.owner().notification_preferences().await.unwrap();
    assert!(
        preferences
            .preference
            .channels
            .contains(&"telegram".to_owned())
    );
    let overview = harness.owner().admin_overview().await.unwrap();
    assert!(
        overview
            .to_string()
            .contains(&format!("{}/reminders", harness.push_url))
    );

    let cleared = harness
        .manage(reqwest::Method::DELETE, "telegram/token")
        .send()
        .await
        .unwrap();
    assert_eq!(cleared.status(), 204);
    assert!(!harness.bot.has_telegram());
    assert_eq!(harness.bot.poll_once(0).await.unwrap(), 0);
}

/// An OpenAI-compatible model server on loopback: answers in turn from a
/// queue and records each request.
#[derive(Clone, Default)]
struct FakeModel {
    answers: Arc<Mutex<std::collections::VecDeque<serde_json::Value>>>,
    requests: Arc<Mutex<Vec<serde_json::Value>>>,
}

impl FakeModel {
    async fn serve(&self) -> String {
        use axum::routing::{get, post};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let completions = self.clone();
        let app =
            axum::Router::new()
                .route(
                    "/v1/models",
                    get(|| async { axum::Json(json!({ "data": [{ "id": "local-model" }] })) }),
                )
                .route(
                    "/v1/chat/completions",
                    post(move |axum::Json(request): axum::Json<serde_json::Value>| {
                        let fake = completions.clone();
                        async move {
                            fake.requests.lock().unwrap().push(request);
                            let message =
                                fake.answers.lock().unwrap().pop_front().unwrap_or_else(
                                    || json!({ "role": "assistant", "content": "OK" }),
                                );
                            axum::Json(json!({
                                "model": "local-model",
                                "choices": [{ "message": message, "finish_reason": "stop" }],
                            }))
                        }
                    }),
                );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        url
    }

    fn answer(&self, message: serde_json::Value) {
        self.answers.lock().unwrap().push_back(message);
    }
}

#[tokio::test]
async fn the_bot_answers_with_its_own_model_set_on_its_page() {
    let harness = Harness::start().await;
    harness.link(OWNER_CHAT).await;
    let model = FakeModel::default();
    let base_url = model.serve().await;
    let send = |method: reqwest::Method, path: &str, body: serde_json::Value| {
        harness.manage(method, path).json(&body).send()
    };

    // A provider: the adapter's rules hold, the key is sealed.
    let missing_url = send(
        reqwest::Method::PUT,
        "model/providers/local",
        json!({ "adapter": "openai-compatible" }),
    )
    .await
    .unwrap();
    assert_eq!(missing_url.status(), 400);
    let saved: serde_json::Value = send(
        reqwest::Method::PUT,
        "model/providers/local",
        json!({
            "adapter": "openai-compatible",
            "base_url": base_url,
            "api_key": { "set": "sk-local-secret" },
            "timeout_seconds": null
        }),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(saved["providers"][0]["has_api_key"], true, "{saved}");
    assert_eq!(saved["providers"][0]["timeout_seconds"], json!(null));
    assert_eq!(saved["uses"], "server");
    let stored = std::fs::read_to_string(harness._directory.path().join("bot/state.json")).unwrap();
    assert!(!stored.contains("sk-local-secret"));
    let models: serde_json::Value = harness
        .manage(reqwest::Method::GET, "model/providers/local/models")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(models["models"], json!(["local-model"]));

    // No model yet: testing says so; routes must name a known provider.
    let untested = harness
        .manage(reqwest::Method::POST, "model/test")
        .send()
        .await
        .unwrap();
    assert_eq!(untested.status(), 409);
    let unknown = send(
        reqwest::Method::PUT,
        "model/routes",
        json!({ "routes": [{ "provider": "elsewhere", "model": "m" }] }),
    )
    .await
    .unwrap();
    assert_eq!(unknown.status(), 400);
    let routed: serde_json::Value = send(
        reqwest::Method::PUT,
        "model/routes",
        json!({ "routes": [{ "provider": "local", "model": "local-model" }] }),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(routed["uses"], "own", "{routed}");
    let tested: serde_json::Value = harness
        .manage(reqwest::Method::POST, "model/test")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tested["reply"], "OK");
    let in_use = harness
        .manage(reqwest::Method::DELETE, "model/providers/local")
        .send()
        .await
        .unwrap();
    assert_eq!(in_use.status(), 409);
    let status: serde_json::Value = harness
        .manage(reqwest::Method::GET, "status")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["assistant"]["uses"], "own", "{status}");

    // The bot's model answers, calling Mnemosyne's tools over MCP.
    model.answer(json!({
        "role": "assistant",
        "content": null,
        "tool_calls": [{
            "id": "call-1",
            "type": "function",
            "function": { "name": "upcoming_reminders", "arguments": "{}" }
        }]
    }));
    model.answer(json!({ "role": "assistant", "content": "Taxes, then the visa." }));
    let answers = harness.say(OWNER_CHAT, "What is due?").await;
    assert_eq!(answers[0].text, "Taxes, then the visa.", "{answers:?}");
    assert!(
        harness.agent.conversations().is_empty(),
        "the service's assistant was not asked"
    );
    let requests = model.requests.lock().unwrap().clone();
    let last = requests.last().unwrap();
    let tool_result = last["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool")
        .expect("the tool result went back to the model");
    assert!(
        tool_result["content"]
            .as_str()
            .unwrap()
            .contains("File taxes"),
        "{tool_result}"
    );
    let tools: Vec<&str> = last["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    assert!(tools.contains(&"remember") && !tools.contains(&"administer"));
    assert_eq!(
        last["messages"][0]["role"], "system",
        "the prompt comes first"
    );

    // Instructions: the service's assistant ones, unless the bot has its own.
    harness
        .owner()
        .administer(
            &json!({ "action": "set_instructions", "task": "assistant", "text": "Be brief." }),
        )
        .await
        .unwrap();
    let system_prompt = || {
        model.requests.lock().unwrap().last().unwrap()["messages"][0]["content"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    harness.say(OWNER_CHAT, "Hi").await;
    assert!(system_prompt().ends_with("always hold:\nBe brief."));
    let too_long = send(
        reqwest::Method::PUT,
        "instructions",
        json!({ "instructions": "x".repeat(8001) }),
    )
    .await
    .unwrap();
    assert_eq!(too_long.status(), 400);
    let saved: serde_json::Value = send(
        reqwest::Method::PUT,
        "instructions",
        json!({ "instructions": " Speak like a pirate. " }),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(saved["instructions"], "Speak like a pirate.", "{saved}");
    assert_eq!(saved["server_instructions"], "Be brief.");
    assert!(
        saved["builtin_prompt"]
            .as_str()
            .unwrap()
            .contains("Mnemosyne")
    );
    harness.say(OWNER_CHAT, "Hi").await;
    let prompt = system_prompt();
    assert!(
        prompt.ends_with("always hold:\nSpeak like a pirate."),
        "{prompt}"
    );

    // Without routes the service's assistant answers again.
    let cleared: serde_json::Value = send(
        reqwest::Method::PUT,
        "model/routes",
        json!({ "routes": [] }),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(cleared["uses"], "server");
    harness.agent.push_turn("From the server.", vec![]);
    let answers = harness.say(OWNER_CHAT, "/new").await;
    assert!(answers[0].text.starts_with("Starting over"));
    let answers = harness.say(OWNER_CHAT, "Hello?").await;
    assert_eq!(answers[0].text, "From the server.");
    let removed = harness
        .manage(reqwest::Method::DELETE, "model/providers/local")
        .send()
        .await
        .unwrap();
    assert_eq!(removed.status(), 204);
}

#[tokio::test]
async fn voice_messages_and_files_go_to_mnemosyne() {
    let harness = Harness::start().await;
    let file = |id: &str, name: Option<&str>, mime: &str, size: u64| TelegramFile {
        file_id: id.to_owned(),
        file_name: name.map(str::to_owned),
        mime_type: Some(mime.to_owned()),
        file_size: Some(size),
    };

    // Not paired: nothing is fetched.
    harness.telegram.push_file(
        OWNER_CHAT,
        "voice",
        file("v0", None, "audio/ogg", 10),
        b"OggS",
    );
    harness.bot.poll_once(0).await.unwrap();
    assert!(harness.telegram.take_sent()[0].text.contains("not linked"));
    harness.link(OWNER_CHAT).await;

    // A voice message: the chat hears the transcript, then what was found.
    harness
        .transcriber
        .push_transcript("Note that Aram sends the deck by Friday.");
    harness.extractor.push_answer(
        json!({ "items": [{
            "entry_type": "commitment",
            "title": "Aram sends the deck",
            "body": "Aram sends the deck by Friday.",
            "attribution": "stated-by-other",
            "speaker": null,
            "quotes": ["Aram sends the deck by Friday."],
            "due": null,
            "stale_after": null,
            "confidence": 0.9
        }]})
        .to_string(),
    );
    harness.telegram.push_file(
        OWNER_CHAT,
        "voice",
        file("v1", None, "audio/ogg", 10),
        b"OggS voice",
    );
    harness.bot.poll_once(0).await.unwrap();
    let answers = harness.telegram.take_sent();
    assert_eq!(
        answers[0].text, "Heard:\nNote that Aram sends the deck by Friday.",
        "{answers:?}"
    );
    assert!(answers[1].text.starts_with("Reading what you said"));
    let heard = harness.transcriber.heard();
    assert_eq!(heard[0].bytes, b"OggS voice");
    assert!(heard[0].file_name.ends_with(".ogg"), "{heard:?}");
    harness.service.process_ingest_queue().await.unwrap();
    harness.bot.poll_once(0).await.unwrap();
    let answers = harness.telegram.take_sent();
    assert!(
        answers[0].text.contains("Aram sends the deck"),
        "{answers:?}"
    );

    // A document is read by the server; what it cannot read is refused.
    harness.extractor.push_answer(r#"{"items": []}"#.to_owned());
    harness.telegram.push_file(
        OWNER_CHAT,
        "document",
        file("d1", Some("plan.md"), "text/markdown", 20),
        b"# Plan\nShip Atlas.",
    );
    harness.bot.poll_once(0).await.unwrap();
    let answers = harness.telegram.take_sent();
    assert!(answers[0].text.starts_with("Reading it"), "{answers:?}");
    harness.telegram.push_file(
        OWNER_CHAT,
        "document",
        file("d2", Some("photo.jpg"), "image/jpeg", 4),
        b"\xFF\xD8\xFF\x00",
    );
    harness.bot.poll_once(0).await.unwrap();
    let answers = harness.telegram.take_sent();
    assert!(
        answers[0]
            .text
            .starts_with("Mnemosyne cannot use `photo.jpg`"),
        "{answers:?}"
    );

    // Larger than Telegram lets bots download.
    harness.telegram.push_file(
        OWNER_CHAT,
        "document",
        file("d3", Some("film.mkv"), "video/x-matroska", 30 * 1024 * 1024),
        b"",
    );
    harness.bot.poll_once(0).await.unwrap();
    assert!(harness.telegram.take_sent()[0].text.contains("20 MB"));
}
