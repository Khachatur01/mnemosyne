//! Reminders over HTTP and MCP: deadlines (moved from entries at start, set
//! directly, or from an accepted proposal), the owner's reminder settings,
//! and the scheduler planning, recording and delivering notices.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{TimeZone, Utc};
use mnemosyne_cli::{CliError, CliNotificationPreferenceUpdate, CliPage, MnemosyneRestClient};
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

fn dated(title: &str, status: &str, key: &str, value: &str) -> Document {
    let mut frontmatter = Frontmatter::new("commitment");
    frontmatter.title = Some(title.to_owned());
    frontmatter.status = Some(status.to_owned());
    frontmatter
        .extra
        .insert(key.to_owned(), YamlValue::String(value.to_owned()));
    Document::new(frontmatter, format!("{title}.\n"))
}

/// An entry as an earlier build wrote it, with a due date.
fn commitment(title: &str, status: &str, due: &str) -> Document {
    dated(title, status, "due", due)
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
            "entries/commitments/taxes.md",
            commitment("File taxes", "active", "2027-03-10"),
        ),
        (
            // As an earlier build kept it: outside `entries/`.
            "commitments/visa.md",
            commitment("Renew visa", "active", "2027-03-12"),
        ),
        (
            "entries/commitments/no-date.md",
            commitment("Someday", "active", "not a date"),
        ),
        (
            "inbox/commitments/proposed.md",
            commitment("Proposed only", "inbox", "2027-03-10"),
        ),
        (
            "entries/commitments/launch.md",
            commitment("Launch Atlas", "contested", "2027-03-10"),
        ),
        (
            "archive/entries/commitments/old.md",
            commitment("Old promise", "archived", "2027-03-10"),
        ),
        (
            "entries/routines/plants.md",
            dated("Water the plants", "active", "remind", "0 9 * * SAT"),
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

async fn rest(
    server: &TestServer,
    method: reqwest::Method,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let mut request = Client::new()
        .request(method, format!("{}{path}", server.base_url))
        .bearer_auth(OWNER_TOKEN);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    (status, response.json().await.unwrap_or(Value::Null))
}

async fn upcoming(server: &TestServer, query: &str) -> Vec<Value> {
    let (status, body) = rest(
        server,
        reqwest::Method::GET,
        &format!("/v1/reminders/upcoming{query}"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    body["reminders"].as_array().unwrap().clone()
}

fn deadline_of<'a>(reminders: &'a [Value], link: &str) -> Option<&'a Value> {
    reminders
        .iter()
        .find(|reminder| reminder["link"] == link && reminder["source"] == "deadline")
}

#[tokio::test]
async fn entries_dates_become_reminders_at_start() {
    let server = start().await;
    let vault = server.service.vault();

    // Live entries lost their dates and schedules; reminders took them over.
    for path in [
        "entries/commitments/taxes.md",
        "entries/commitments/visa.md",
        "entries/commitments/no-date.md",
        "entries/commitments/launch.md",
        "entries/routines/plants.md",
    ] {
        let document = vault.read(&EntryPath::new(path).unwrap()).unwrap();
        for key in ["due", "remind", "remind_until"] {
            assert!(
                !document.frontmatter.extra.contains_key(key),
                "{path}: {key}"
            );
        }
    }
    // Proposals keep theirs until accepted; archived entries are history.
    for path in [
        "inbox/commitments/proposed.md",
        "archive/entries/commitments/old.md",
    ] {
        let document = vault.read(&EntryPath::new(path).unwrap()).unwrap();
        assert!(document.frontmatter.extra.contains_key("due"), "{path}");
    }

    let reminders = upcoming(&server, "").await;
    for (link, due) in [
        ("entries/commitments/taxes.md", "2027-03-10"),
        ("entries/commitments/visa.md", "2027-03-12"),
        ("entries/commitments/launch.md", "2027-03-10"),
    ] {
        let deadline = deadline_of(&reminders, link).unwrap_or_else(|| panic!("{link}"));
        assert_eq!(deadline["due"], due);
        assert_eq!(deadline["repeat"], "deadline");
    }
    assert!(deadline_of(&reminders, "entries/commitments/no-date.md").is_none());
    assert!(deadline_of(&reminders, "inbox/commitments/proposed.md").is_none());
    let plants = reminders
        .iter()
        .find(|reminder| reminder["link"] == "entries/routines/plants.md")
        .unwrap();
    assert_eq!(plants["source"], "set");
    assert_eq!(plants["repeat"], "0 9 * * SAT");
    assert_eq!(reminders.len(), 4, "{reminders:?}");

    // Only one entry's reminders.
    let visa = upcoming(&server, "?link=entries/commitments/visa.md").await;
    assert_eq!(visa.len(), 1);
    assert_eq!(visa[0]["title"], "Renew visa");
}

#[tokio::test]
async fn preferences_ticks_and_deadlines_met() {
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

    // Tick on Mar 9, 10:00 UTC: one day ahead of taxes and the launch. The
    // plants' schedule fired months before: recorded, too late to send.
    let first_tick = Utc.with_ymd_and_hms(2027, 3, 9, 10, 0, 0).unwrap();
    let report = server.service.run_reminder_tick(first_tick).await.unwrap();
    assert_eq!(report.new_reminders, 3);
    assert_eq!(report.delivery.delivered, 2);
    assert_eq!(
        delivered_slots(&server.journal),
        [
            (
                "entries/commitments/launch.md".to_owned(),
                "before-1".to_owned()
            ),
            (
                "entries/commitments/taxes.md".to_owned(),
                "before-1".to_owned()
            ),
        ],
        "not the inbox proposal, not the undated one, not the visa yet"
    );
    let again = server.service.run_reminder_tick(first_tick).await.unwrap();
    assert_eq!(again.new_reminders, 0);
    assert_eq!(again.delivery.delivered, 0);

    // Taxes are done: its notice marked done ends the deadline.
    let feed = owner.list_reminders(CliPage::default()).await.unwrap();
    let taxes_notice = feed
        .reminders
        .iter()
        .find(|record| record.entry_path.as_deref() == Some("entries/commitments/taxes.md"))
        .unwrap()
        .event_id
        .clone();
    let (status, body) = rest(
        &server,
        reqwest::Method::POST,
        &format!("/v1/reminders/{taxes_notice}/done"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(deadline_of(&upcoming(&server, "").await, "entries/commitments/taxes.md").is_none());

    let stranger = MnemosyneRestClient::new(&server.base_url, "mnem_stranger").unwrap();
    assert_eq!(
        status_of(
            stranger
                .list_reminders(CliPage::default())
                .await
                .unwrap_err()
        ),
        401
    );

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
            ("entries/commitments/launch.md".to_owned(), "due".to_owned()),
            (
                "entries/commitments/visa.md".to_owned(),
                "before-2".to_owned()
            ),
        ]
    );

    // The reminder feed, newest first, with delivery outcomes.
    let feed = owner.list_reminders(CliPage::default()).await.unwrap();
    assert_eq!(feed.reminders.len(), 5);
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

    // The launch is overdue the next day, until it is finished.
    let launch_id = deadline_of(
        &upcoming(&server, "").await,
        "entries/commitments/launch.md",
    )
    .unwrap()["reminder_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let third_tick = Utc.with_ymd_and_hms(2027, 3, 11, 10, 0, 0).unwrap();
    server.service.run_reminder_tick(third_tick).await.unwrap();
    assert!(delivered_slots(&server.phone).contains(&(
        "entries/commitments/launch.md".to_owned(),
        "overdue-0".to_owned()
    )));
    let (status, finished) = rest(
        &server,
        reqwest::Method::POST,
        &format!("/v1/reminders/upcoming/{launch_id}/done"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{finished}");
    assert_eq!(finished["state"], "finished");
    let fourth_tick = Utc.with_ymd_and_hms(2027, 3, 12, 10, 0, 0).unwrap();
    server.service.run_reminder_tick(fourth_tick).await.unwrap();
    assert!(
        !delivered_slots(&server.phone)
            .iter()
            .any(|(path, slot)| path == "entries/commitments/launch.md" && slot == "overdue-1")
    );
}

#[tokio::test]
async fn deadlines_are_set_directly_or_by_accepting_a_proposal() {
    let server = start().await;
    let today = Utc::now().date_naive();
    let soon = (today + chrono::Duration::days(20)).to_string();

    let set = tool_payload(
        &mcp_tool(
            &server,
            "set_reminder",
            json!({ "message": "Send the report", "due": soon, "link": "entries/commitments/visa" }),
        )
        .await,
    );
    assert_eq!(set["repeat"], "deadline");
    assert_eq!(set["due"], soon);
    assert_eq!(set["link"], "entries/commitments/visa.md");
    assert!(set["next_fire_at"].is_null(), "{set}");

    let yesterday = (today - chrono::Duration::days(2)).to_string();
    for refused in [
        json!({ "message": "Late", "due": yesterday }),
        json!({ "message": "Zone", "due": soon, "timezone": "Asia/Yerevan" }),
        json!({ "message": "Both", "due": soon, "in": "10m" }),
    ] {
        let reply = mcp_tool(&server, "set_reminder", refused.clone()).await;
        assert!(reply["error"].is_object(), "{refused} -> {reply}");
    }

    let finished = tool_payload(
        &mcp_tool(
            &server,
            "finish_reminder",
            json!({ "reminder_id": set["reminder_id"] }),
        )
        .await,
    );
    assert_eq!(finished["state"], "finished");

    // A proposal's date becomes a deadline linked to the accepted entry.
    let (status, proposed) = rest(
        &server,
        reqwest::Method::POST,
        "/v1/inbox",
        Some(json!({
            "entry_type": "project",
            "title": "Ship the garden plan",
            "body": "The garden plan ships.",
            "due": soon
        })),
    )
    .await;
    assert_eq!(status, 201, "{proposed}");
    let inbox_path = proposed["inbox_path"].as_str().unwrap().to_owned();
    let (status, accepted) = rest(
        &server,
        reqwest::Method::POST,
        "/v1/inbox/review",
        Some(json!({ "decision": "accept", "inbox_path": inbox_path })),
    )
    .await;
    assert_eq!(status, 200, "{accepted}");
    let final_path = accepted["final_path"].as_str().unwrap().to_owned();
    let entry = server
        .service
        .vault()
        .read(&EntryPath::new(&final_path).unwrap())
        .unwrap();
    assert!(!entry.frontmatter.extra.contains_key("due"));
    let linked = upcoming(&server, &format!("?link={final_path}")).await;
    assert_eq!(linked.len(), 1, "{linked:?}");
    assert_eq!(linked[0]["due"], soon);
    assert_eq!(linked[0]["title"], "Ship the garden plan");

    // Entries take no dates of their own any more.
    let (status, _) = rest(
        &server,
        reqwest::Method::PATCH,
        &format!("/v1/entries/{final_path}"),
        Some(json!({ "due": soon })),
    )
    .await;
    assert!(status == 400 || status == 422, "{status}");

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
            .any(|entry_type| entry_type["name"] == "commitment"
                && entry_type.get("due_dates").is_none()),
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

    let linked = tool_payload(
        &mcp_tool(
            &server,
            "upcoming_reminders",
            json!({ "link": "entries/commitments/taxes.md" }),
        )
        .await,
    );
    assert_eq!(linked["reminders"].as_array().unwrap().len(), 1, "{linked}");
}
