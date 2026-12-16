//! The bot against a real `mnemosyne-server` (and its webhook channel), with
//! a recording stand-in for Telegram: linking, capture, review, commitments,
//! reminders pushed by the service, and unlinking.

use std::collections::{BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};

use chrono::{TimeZone, Utc};
use mnemosyne_cli::{CliNotificationPreferenceUpdate, MnemosyneRestClient};
use mnemosyne_core::SpaceId;
use mnemosyne_llm::{
    HashingEmbedder, LlmTask, ModelRouter, ScriptedChatModel, ScriptedReaderAndJudge,
};
use mnemosyne_notify::{ChannelConfig, ChannelKind, DeliveryChannel, NotifyConfig, WebhookChannel};
use mnemosyne_okf::{Document, Frontmatter};
use mnemosyne_policy::{Operation, PrincipalKind, SpaceRole};
use mnemosyne_server::{
    MembershipConfig, MnemosyneService, PrincipalConfig, ServerConfig, SpaceConfig, TokenConfig,
    build_router,
};
use mnemosyne_store::{Committer, EntryPath, SpaceRepository};
use mnemosyne_telegram::api::{
    Button, CallbackQuery, Chat, Message, TelegramApi, TelegramError, TelegramFuture, Update,
};
use mnemosyne_telegram::{Bot, BotState, push_router};
use serde_json::json;
use serde_yaml_ng::Value as YamlValue;
use tokio::net::TcpListener;

const ALICE_TOKEN: &str = "mem_alice_bot_secret_00000001";
const PUSH_SECRET: &str = "push-secret-for-the-bot-tests";
const ALICE_CHAT: i64 = 100;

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
        let private = SpaceId::new("private").unwrap();
        let space_path = root.join("spaces/private");
        let repository = SpaceRepository::init_or_open(&space_path, Committer::default()).unwrap();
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
            policy_db_path: root.join("state/policy.turso"),
            raw_archive_path: Some(root.join("raw")),
            committer_name: "memory-test".to_owned(),
            committer_email: "memory-test@localhost".to_owned(),
            spaces: vec![SpaceConfig {
                id: private.clone(),
                path: space_path,
                private: false,
                owner_names: Vec::new(),
            }],
            principals: vec![PrincipalConfig {
                id: "alice".to_owned(),
                display_name: "Alice".to_owned(),
                kind: PrincipalKind::User,
            }],
            memberships: vec![MembershipConfig {
                space: private.clone(),
                principal: "alice".to_owned(),
                role: SpaceRole::owner(),
            }],
            tokens: vec![TokenConfig {
                id: "tok-alice".to_owned(),
                principal: "alice".to_owned(),
                description: None,
                token_hash: None,
                token_file: None,
                raw_token: Some(ALICE_TOKEN.to_owned()),
                spaces: BTreeSet::from([private.clone()]),
                operations: Operation::all(),
            }],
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
        let router = ModelRouter::default()
            .with_chat_model(
                LlmTask::Chat,
                Arc::new(ScriptedReaderAndJudge::new(
                    extractor.clone(),
                    Arc::new(ScriptedChatModel::new("judge", [])),
                )),
            )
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
            _directory: directory,
        }
    }

    fn alice(&self) -> MnemosyneRestClient {
        MnemosyneRestClient::new(&self.server_url, ALICE_TOKEN).unwrap()
    }

    /// The bot's answers to one message.
    async fn say(&self, chat_id: i64, text: &str) -> Vec<Sent> {
        self.telegram.push_message(chat_id, "private", text);
        self.bot.poll_once(0).await.unwrap();
        self.telegram.take_sent()
    }

    async fn link_alice(&self) {
        let code = self.alice().create_link_code().await.unwrap().code;
        let answers = self.say(ALICE_CHAT, &format!("/link {code}")).await;
        assert!(
            answers[0].text.starts_with("Linked to Alice"),
            "{answers:?}"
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
    let answers = harness.say(200, "/link nonsense").await;
    assert!(
        answers[0].text.contains("does not look like"),
        "{answers:?}"
    );
    assert!(harness.state.chat(200).is_none());

    // A group would let its members act as the user: ignored, even for /link.
    let code = harness.alice().create_link_code().await.unwrap().code;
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
    harness.link_alice().await;
    let private = SpaceId::new("private").unwrap();

    // Capture: one writable space, so no choice is needed.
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
        .say(ALICE_CHAT, "I always want a window seat.")
        .await;
    assert!(
        answers[0].text.starts_with("Reading it for private"),
        "{answers:?}"
    );
    // The server's worker reads it; the bot's next pass tells the chat.
    harness.service.process_ingest_queue().await.unwrap();
    harness.bot.poll_once(0).await.unwrap();
    let answers = harness.telegram.take_sent();
    assert!(
        answers[0].text.contains("Captured in private"),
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
    let answers = harness.say(ALICE_CHAT, "/inbox").await;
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
    let verdict = harness.press(ALICE_CHAT, &answers[0].buttons[0]).await;
    assert!(verdict.starts_with("Accepted as "), "{verdict}");
    let again = harness.press(ALICE_CHAT, &answers[0].buttons[0]).await;
    assert!(again.contains("expired"), "a button works once: {again}");
    let answers = harness.say(ALICE_CHAT, "/inbox").await;
    assert!(answers[0].text.contains("Nothing waits"), "{answers:?}");

    // Search finds what was accepted.
    let answers = harness.say(ALICE_CHAT, "/search window seat").await;
    assert!(answers[0].text.contains("Window seat"), "{answers:?}");

    // Commitments with a Done button.
    let answers = harness.say(ALICE_CHAT, "/tasks").await;
    assert_eq!(answers.len(), 2, "{answers:?}");
    let taxes = answers
        .iter()
        .find(|answer| answer.text.contains("File taxes"))
        .unwrap();
    assert!(taxes.text.contains("due 2027-03-10"));
    assert_eq!(
        harness.press(ALICE_CHAT, &taxes.buttons[0]).await,
        "Marked done."
    );
    let open = harness
        .alice()
        .list_commitments(&[private], Default::default())
        .await
        .unwrap();
    assert_eq!(open.commitments.len(), 1);
    assert_eq!(open.commitments[0].title.as_deref(), Some("Renew visa"));

    // /space names the only choice and refuses others.
    let answers = harness.say(ALICE_CHAT, "/space").await;
    assert!(answers[0].text.contains("private"), "{answers:?}");
    let answers = harness.say(ALICE_CHAT, "/space elsewhere").await;
    assert!(answers[0].text.contains("cannot capture"), "{answers:?}");
}

#[tokio::test]
async fn the_service_pushes_reminders_with_complete_and_snooze_buttons() {
    let harness = Harness::start().await;
    harness.link_alice().await;

    harness
        .alice()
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
    assert_eq!(reminder.chat_id, ALICE_CHAT);
    assert!(reminder.text.starts_with("Due today"), "{}", reminder.text);
    assert_eq!(reminder.buttons[0].label, "Complete");
    assert_eq!(reminder.buttons[1].label, "Snooze 10 min");
    assert_eq!(
        harness.press(ALICE_CHAT, &reminder.buttons[1]).await,
        "Snoozed for 10 minutes."
    );
    assert_eq!(
        harness.press(ALICE_CHAT, &reminder.buttons[0]).await,
        "Marked done."
    );
}

#[tokio::test]
async fn the_reminder_endpoint_checks_its_secret_and_knows_its_users() {
    let harness = Harness::start().await;
    let client = reqwest::Client::new();
    let body = json!({
        "event": { "principal_id": "alice", "space_id": "private", "entry_path": "commitments/visa.md" },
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

    harness.link_alice().await;
    let delivered = client
        .post(&url)
        .bearer_auth(PUSH_SECRET)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(delivered.status(), 200);
    assert_eq!(harness.telegram.sent().len(), 1);
}

#[tokio::test]
async fn unlinking_revokes_the_token_and_a_revoked_link_is_noticed() {
    let harness = Harness::start().await;
    harness.link_alice().await;
    let token = harness.state.chat(ALICE_CHAT).unwrap().token;
    let chat_client = MnemosyneRestClient::new(&harness.server_url, &token).unwrap();
    assert!(chat_client.session().await.is_ok());

    let answers = harness.say(ALICE_CHAT, "/unlink").await;
    assert!(answers[0].text.contains("Unlinked"), "{answers:?}");
    assert!(harness.state.chat(ALICE_CHAT).is_none());
    assert_eq!(
        chat_client.session().await.unwrap_err().http_status(),
        Some(401)
    );

    // Linking again, then an admin-style revocation behind the bot's back.
    harness.link_alice().await;
    let token = harness.state.chat(ALICE_CHAT).unwrap().token;
    MnemosyneRestClient::new(&harness.server_url, &token)
        .unwrap()
        .unlink_chat()
        .await
        .unwrap();
    let answers = harness.say(ALICE_CHAT, "/tasks").await;
    assert!(answers[0].text.contains("revoked"), "{answers:?}");
    assert!(harness.state.chat(ALICE_CHAT).is_none());
}
