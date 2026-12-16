//! M4 over HTTP: completing commitments, the owner's reminder settings, and
//! the scheduler planning, recording and delivering reminders.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{NaiveDate, TimeZone, Utc};
use mnemosyne_cli::{
    CliCommitmentsFilter, CliCompleteCommitmentRequest, CliError, CliNotificationPreferenceUpdate,
    CliPage, MnemosyneRestClient,
};
use mnemosyne_llm::ModelRouter;
use mnemosyne_notify::{
    ChannelConfig, ChannelKind, DeliveryChannel, NotificationPreference, NotifyConfig,
    RecordingChannel,
};
use mnemosyne_okf::{Document, Frontmatter};
use mnemosyne_server::{MnemosyneService, ServerConfig, build_router};
use mnemosyne_store::{Committer, EntryPath, Vault};
use reqwest::Client;
use serde_json::{Value, json};
use serde_yaml_ng::Value as YamlValue;
use tokio::net::TcpListener;

const OWNER_TOKEN: &str = "mnem_owner_reminders_secret_01";

struct TestServer {
    base_url: String,
    service: Arc<MnemosyneService>,
    journal: Arc<RecordingChannel>,
    phone: Arc<RecordingChannel>,
    _directory: tempfile::TempDir,
}

fn commitment(title: &str, status: &str, due: &str) -> Document {
    let mut frontmatter = Frontmatter::new("commitment");
    frontmatter.title = Some(title.to_owned());
    frontmatter.status = Some(status.to_owned());
    frontmatter
        .extra
        .insert("due".to_owned(), YamlValue::String(due.to_owned()));
    Document::new(frontmatter, format!("{title}.\n"))
}

async fn start() -> TestServer {
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("state");
    let mut config = ServerConfig::in_state_dir(&state);
    config.owner_token = Some(OWNER_TOKEN.to_owned());
    config.notify = NotifyConfig {
        db_path: Some(state.join("notify.turso")),
        channels: vec![ChannelConfig {
            name: "journal".to_owned(),
            kind: ChannelKind::Log,
            url: None,
            bearer_token_env: None,
            bearer_token_file: None,
            bearer_token: None,
            timeout_seconds: 5,
        }],
        preference: Some(NotificationPreference {
            channels: ["journal"]
                .into_iter()
                .map(|name| mnemosyne_core::ChannelName::new(name).unwrap())
                .collect(),
            ..NotificationPreference::default()
        }),
        ..NotifyConfig::default()
    };

    let vault = Vault::init_or_open(&config.vault(), Committer::default()).unwrap();
    for (path, document) in [
        (
            "commitments/taxes.md",
            commitment("File taxes", "active", "2027-03-10"),
        ),
        (
            "commitments/visa.md",
            commitment("Renew visa", "active", "2027-03-12"),
        ),
        (
            "commitments/no-date.md",
            commitment("Someday", "active", "not a date"),
        ),
        (
            "inbox/commitments/proposed.md",
            commitment("Proposed only", "inbox", "2027-03-10"),
        ),
        (
            "commitments/launch.md",
            commitment("Launch Atlas", "contested", "2027-03-10"),
        ),
    ] {
        vault
            .write(&EntryPath::new(path).unwrap(), &document, "seed")
            .unwrap();
    }

    let journal = Arc::new(RecordingChannel::new("journal"));
    let phone = Arc::new(RecordingChannel::new("phone"));
    let channels: BTreeMap<String, Arc<dyn DeliveryChannel>> = BTreeMap::from([
        (
            "journal".to_owned(),
            journal.clone() as Arc<dyn DeliveryChannel>,
        ),
        (
            "phone".to_owned(),
            phone.clone() as Arc<dyn DeliveryChannel>,
        ),
    ]);
    let service = Arc::new(
        MnemosyneService::from_config_with_channels(&config, ModelRouter::default(), channels)
            .await
            .unwrap(),
    );
    assert_eq!(
        service.reminder_tick_period(),
        Some(std::time::Duration::from_secs(300))
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = build_router(service.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    TestServer {
        base_url: format!("http://{address}"),
        service,
        journal,
        phone,
        _directory: directory,
    }
}

fn status_of(error: CliError) -> u16 {
    match error {
        CliError::HttpStatus { status, .. } => status,
        other => panic!("expected an HTTP status, got {other}"),
    }
}

fn delivered_slots(channel: &RecordingChannel) -> Vec<(String, String)> {
    let mut slots: Vec<_> = channel
        .delivered()
        .into_iter()
        .map(|event| (event.entry_path.unwrap_or_default(), event.slot))
        .collect();
    slots.sort();
    slots
}

fn complete(path: &str) -> CliCompleteCommitmentRequest {
    CliCompleteCommitmentRequest {
        path: path.to_owned(),
        completed_on: None,
        reopen: false,
    }
}

#[tokio::test]
async fn preferences_ticks_and_completion() {
    let server = start().await;
    let owner = MnemosyneRestClient::new(&server.base_url, OWNER_TOKEN).unwrap();

    // Settings: config seeds the owner's.
    let view = owner.notification_preferences().await.unwrap();
    assert_eq!(view.source, "config");
    assert_eq!(view.preference.lead_days, [1]);
    assert_eq!(view.available_channels, ["journal", "phone"]);

    for bad_update in [
        CliNotificationPreferenceUpdate {
            channels: Some(vec!["pager".to_owned()]),
            ..Default::default()
        },
        CliNotificationPreferenceUpdate {
            deliver_at: Some("8 o'clock".to_owned()),
            ..Default::default()
        },
        CliNotificationPreferenceUpdate {
            timezone: Some("Mars/Olympus".to_owned()),
            ..Default::default()
        },
    ] {
        let error = owner
            .update_notification_preferences(&bad_update)
            .await
            .unwrap_err();
        let status = status_of(error);
        assert!(status == 400 || status == 422, "{bad_update:?} -> {status}");
    }

    // Tick on Mar 9, 10:00 UTC: one day ahead of taxes and the launch.
    let first_tick = Utc.with_ymd_and_hms(2027, 3, 9, 10, 0, 0).unwrap();
    let report = server.service.run_reminder_tick(first_tick).await.unwrap();
    assert_eq!(report.new_reminders, 2);
    assert_eq!(report.delivery.delivered, 2);
    assert_eq!(
        delivered_slots(&server.journal),
        [
            ("commitments/launch.md".to_owned(), "before-1".to_owned()),
            ("commitments/taxes.md".to_owned(), "before-1".to_owned()),
        ],
        "not the inbox proposal, not the undated one, not the visa yet"
    );
    let again = server.service.run_reminder_tick(first_tick).await.unwrap();
    assert_eq!(again.new_reminders, 0);
    assert_eq!(again.delivery.delivered, 0);

    // Completing.
    let done = owner
        .complete_commitment(&CliCompleteCommitmentRequest {
            completed_on: Some(NaiveDate::from_ymd_opt(2027, 3, 9).unwrap()),
            ..complete("commitments/taxes.md")
        })
        .await
        .unwrap();
    assert_eq!(done.completed, NaiveDate::from_ymd_opt(2027, 3, 9));
    for (path, expected_status) in [
        ("inbox/commitments/proposed.md", 409),
        ("commitments/missing.md", 404),
    ] {
        let error = owner
            .complete_commitment(&complete(path))
            .await
            .unwrap_err();
        assert_eq!(status_of(error), expected_status, "{path}");
    }
    let stranger = MnemosyneRestClient::new(&server.base_url, "mnem_stranger").unwrap();
    assert_eq!(
        status_of(
            stranger
                .complete_commitment(&complete("commitments/visa.md"))
                .await
                .unwrap_err()
        ),
        401
    );

    let open = owner
        .list_commitments(CliCommitmentsFilter::default())
        .await
        .unwrap();
    let open_paths: Vec<_> = open
        .commitments
        .iter()
        .map(|item| item.path.as_str())
        .collect();
    assert_eq!(
        open_paths,
        [
            "commitments/launch.md",
            "commitments/visa.md",
            "commitments/no-date.md"
        ]
    );
    let with_done = owner
        .list_commitments(CliCommitmentsFilter {
            include_completed: true,
            ..CliCommitmentsFilter::default()
        })
        .await
        .unwrap();
    let taxes = with_done
        .commitments
        .iter()
        .find(|item| item.path == "commitments/taxes.md")
        .unwrap();
    assert_eq!(taxes.completed, NaiveDate::from_ymd_opt(2027, 3, 9));

    // The owner moves reminders to the phone, two days ahead, 08:00 in Yerevan.
    let view = owner
        .update_notification_preferences(&CliNotificationPreferenceUpdate {
            channels: Some(vec!["phone".to_owned()]),
            lead_days: Some(vec![2]),
            deliver_at: Some("08:00".to_owned()),
            timezone: Some("Asia/Yerevan".to_owned()),
            ..CliNotificationPreferenceUpdate::default()
        })
        .await
        .unwrap();
    assert_eq!(view.source, "user");
    assert!(view.preference.enabled, "saving settings opts in");
    assert_eq!(view.preference.timezone, "Asia/Yerevan");

    // Mar 10, 10:00 UTC: taxes is done; the launch is due today; the visa
    // reaches its two-day lead (08:00 in Yerevan is 04:00 UTC).
    let second_tick = Utc.with_ymd_and_hms(2027, 3, 10, 10, 0, 0).unwrap();
    let report = server.service.run_reminder_tick(second_tick).await.unwrap();
    assert_eq!(report.new_reminders, 2);
    assert_eq!(
        delivered_slots(&server.phone),
        [
            ("commitments/launch.md".to_owned(), "due".to_owned()),
            ("commitments/visa.md".to_owned(), "before-2".to_owned()),
        ]
    );

    // The reminder feed, newest first, with delivery outcomes.
    let feed = owner.list_reminders(CliPage::default()).await.unwrap();
    assert_eq!(feed.reminders.len(), 4);
    assert_eq!(feed.reminders[0].deliveries[0].state, "delivered");
    assert_eq!(
        owner
            .list_reminders(CliPage {
                limit: Some(1),
                offset: None
            })
            .await
            .unwrap()
            .reminders
            .len(),
        1
    );

    // Reopening brings it back.
    let reopened = owner
        .complete_commitment(&CliCompleteCommitmentRequest {
            reopen: true,
            ..complete("commitments/taxes.md")
        })
        .await
        .unwrap();
    assert_eq!(reopened.completed, None);
    let open_again = owner
        .list_commitments(CliCommitmentsFilter::default())
        .await
        .unwrap();
    assert!(
        open_again
            .commitments
            .iter()
            .any(|item| item.path == "commitments/taxes.md")
    );
}

#[tokio::test]
async fn mcp_complete_commitment_and_unconfigured_reminders() {
    let server = start().await;
    let completed = tool_payload(
        &mcp_tool(
            &server,
            "complete_commitment",
            json!({ "path": "commitments/visa.md", "completed_on": "2027-03-11" }),
        )
        .await,
    );
    assert_eq!(completed["completed"], "2027-03-11");

    let listed = tool_payload(
        &mcp_tool(
            &server,
            "list_commitments",
            json!({ "include_completed": true }),
        )
        .await,
    );
    let visa = listed["commitments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["path"] == "commitments/visa.md")
        .unwrap()
        .clone();
    assert_eq!(visa["completed"], "2027-03-11");

    // A server without `[notify] db_path` has no scheduler.
    let directory = tempfile::tempdir().unwrap();
    let bare = ServerConfig::in_state_dir(directory.path());
    let bare_service = MnemosyneService::from_config_with_models(&bare, ModelRouter::default())
        .await
        .unwrap();
    assert!(bare_service.reminder_tick_period().is_none());
    assert!(bare_service.run_reminder_tick(Utc::now()).await.is_err());
}

#[tokio::test]
async fn the_session_says_what_the_server_offers() {
    let server = start().await;
    let owner = MnemosyneRestClient::new(&server.base_url, OWNER_TOKEN).unwrap();
    let session = owner.session().await.unwrap();
    assert!(session.reminders_available);
    assert!(
        session
            .entry_types
            .iter()
            .any(|entry_type| entry_type["name"] == "commitment"),
        "{:?}",
        session.entry_types
    );

    let stranger = MnemosyneRestClient::new(&server.base_url, "mnem_not_the_owner").unwrap();
    assert_eq!(status_of(stranger.session().await.unwrap_err()), 401);
}

async fn mcp_tool(server: &TestServer, name: &str, arguments: Value) -> Value {
    Client::new()
        .post(format!("{}/mcp", server.base_url))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

/// The tool result's JSON payload (MCP wraps it as text content).
fn tool_payload(reply: &Value) -> Value {
    let text = reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("no tool result: {reply}"));
    serde_json::from_str(text).unwrap()
}

#[tokio::test]
async fn mcp_offers_whoami_reminder_settings_and_the_reminder_feed() {
    let server = start().await;

    let session = tool_payload(&mcp_tool(&server, "whoami", json!({})).await);
    assert_eq!(session["reminders_available"], true);

    // No arguments reads; any field changes.
    let settings = tool_payload(&mcp_tool(&server, "reminder_settings", json!({})).await);
    assert_eq!(settings["source"], "config");
    let settings = tool_payload(
        &mcp_tool(
            &server,
            "reminder_settings",
            json!({ "channels": ["phone"], "lead_days": [3], "deliver_at": "08:00", "timezone": "Asia/Yerevan" }),
        )
        .await,
    );
    assert_eq!(settings["source"], "user");
    assert_eq!(settings["preference"]["lead_days"], json!([3]));
    assert_eq!(settings["preference"]["timezone"], "Asia/Yerevan");
    let refused = mcp_tool(&server, "reminder_settings", json!({ "colour": "red" })).await;
    assert!(refused["error"].is_object(), "{refused}");

    server
        .service
        .run_reminder_tick(Utc.with_ymd_and_hms(2027, 3, 9, 10, 0, 0).unwrap())
        .await
        .unwrap();
    let feed = tool_payload(&mcp_tool(&server, "list_reminders", json!({ "limit": 5 })).await);
    assert!(!feed["reminders"].as_array().unwrap().is_empty(), "{feed}");
}
