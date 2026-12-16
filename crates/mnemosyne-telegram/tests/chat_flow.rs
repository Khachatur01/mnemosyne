//! The bot against a real `mnemosyne-server` (and its webhook channel), with
//! a recording stand-in for Telegram: linking, capture, review, commitments,
//! reminders pushed by the service to every linked chat, and unlinking.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use chrono::{TimeZone, Utc};
use mnemosyne_cli::{CliNotificationPreferenceUpdate, MnemosyneRestClient};
use mnemosyne_llm::{HashingEmbedder, ModelRouter, ScriptedChatModel, ScriptedReaderAndJudge};
use mnemosyne_notify::{ChannelConfig, ChannelKind, DeliveryChannel, NotifyConfig, WebhookChannel};
use mnemosyne_okf::{Document, Frontmatter};
use mnemosyne_server::{MnemosyneService, ServerConfig, build_router};
use mnemosyne_store::{Committer, EntryPath, Vault};
use mnemosyne_telegram::api::{
    Button, CallbackQuery, Chat, Message, TelegramApi, TelegramError, TelegramFuture, Update,
};
use mnemosyne_telegram::state::LinkedChat;
use mnemosyne_telegram::{Bot, BotState, push_router};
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
}

impl FakeTelegram {
    fn push_message(&self, chat_id: i64, kind: &str, text: &str) {
        let update_id = self.next_id();
        self.updates.lock().unwrap().push_back(Update {
            update_id,
            message: Some(Message {
                message_id: update_id,
                chat: Chat {
                    id: chat_id,
                    kind: kind.to_owned(),
                },
                text: Some(text.to_owned()),
            }),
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
                message: Some(Message {
                    message_id: 1,
                    chat: Chat {
                        id: chat_id,
                        kind: "private".to_owned(),
                    },
                    text: None,
                }),
            }),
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
    _directory: tempfile::TempDir,
}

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
        let state = Arc::new(BotState::open(&root.join("bot/state.json")).unwrap());
        let bot = Arc::new(Bot::new(
            telegram.clone(),
            state.clone(),
            server_url.clone(),
        ));
        let push_app = push_router(bot.clone(), PUSH_SECRET.to_owned());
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

    async fn link(&self, chat_id: i64) {
        let code = self.owner().create_link_code().await.unwrap().code;
        let answers = self.say(chat_id, &format!("/link {code}")).await;
        assert!(answers[0].text.starts_with("Linked."), "{answers:?}");
        // The code was traded for the owner token itself.
        assert_eq!(self.state.chat(chat_id).unwrap().token, OWNER_TOKEN);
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
    let answers = harness.say(200, "/link nonsense").await;
    assert!(
        answers[0].text.contains("does not look like"),
        "{answers:?}"
    );
    assert!(harness.state.chat(200).is_none());

    // A group would let its members act as the user: ignored, even for /link.
    let code = harness.owner().create_link_code().await.unwrap().code;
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

    // Commitments with a Done button.
    let answers = harness.say(OWNER_CHAT, "/tasks").await;
    assert_eq!(answers.len(), 2, "{answers:?}");
    let taxes = answers
        .iter()
        .find(|answer| answer.text.contains("File taxes"))
        .unwrap();
    assert!(taxes.text.contains("due 2027-03-10"));
    assert_eq!(
        harness.press(OWNER_CHAT, &taxes.buttons[0]).await,
        "Marked done."
    );
    let open = harness
        .owner()
        .list_commitments(Default::default())
        .await
        .unwrap();
    assert_eq!(open.commitments.len(), 1);
    assert_eq!(open.commitments[0].title.as_deref(), Some("Renew visa"));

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
            name: "list_commitments".to_owned(),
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
async fn the_service_pushes_reminders_with_complete_and_snooze_buttons() {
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
    assert_eq!(reminder.buttons[0].label, "Complete");
    assert_eq!(reminder.buttons[1].label, "Snooze 10 min");
    assert_eq!(
        harness.press(OWNER_CHAT, &reminder.buttons[1]).await,
        "Snoozed for 10 minutes."
    );
    assert_eq!(
        harness.press(OWNER_CHAT, &reminder.buttons[0]).await,
        "Marked done."
    );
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
            .all(|message| message.buttons[0].label == "Complete")
    );
}

#[tokio::test]
async fn unlinking_forgets_the_token_and_a_refused_token_is_noticed() {
    let harness = Harness::start().await;
    harness.link(OWNER_CHAT).await;

    // Unlinking is local: the token is the owner's, so the service keeps it.
    let answers = harness.say(OWNER_CHAT, "/unlink").await;
    assert!(answers[0].text.contains("Unlinked"), "{answers:?}");
    assert!(harness.state.chat(OWNER_CHAT).is_none());
    assert!(harness.owner().session().await.is_ok());
    let answers = harness.say(OWNER_CHAT, "/tasks").await;
    assert!(answers[0].text.contains("not linked"), "{answers:?}");

    // A token the service no longer takes (the owner token was replaced)
    // ends the link, with a word on how to link again.
    harness
        .state
        .link(
            OWNER_CHAT,
            LinkedChat::new("mem_replaced_owner_token_0000002".to_owned()),
        )
        .unwrap();
    let answers = harness.say(OWNER_CHAT, "/tasks").await;
    assert!(answers[0].text.contains("no longer accepts"), "{answers:?}");
    assert!(harness.state.chat(OWNER_CHAT).is_none());
}
