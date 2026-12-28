//! Reminders over HTTP and MCP: deadlines and scheduled reminders, the
//! owner's reminder settings, and the scheduler planning, recording, and
//! delivering notices.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use chrono::{TimeZone, Utc};
use mnemosyne_cli::{
    CliCreateEntryRequest, CliError, CliNotificationPreferenceUpdate, CliPage, MnemosyneRestClient,
};
use mnemosyne_llm::ModelRouter;
use mnemosyne_notify::{
    ChannelConfig, ChannelKind, DeliveryChannel, ManualReminder, ManualReminderState,
    NotificationPreference, NotifyConfig, RecordingChannel, ReminderSchedule,
};
use mnemosyne_server::{MnemosyneService, ServerConfig, build_router};
use reqwest::Client;
use serde_json::{Value, json};
use tokio::net::TcpListener;

const OWNER_TOKEN: &str = "mnem_owner_reminders_secret_01";

struct TestServer {
    base_url: String,
    service: Arc<MnemosyneService>,
    journal: Arc<RecordingChannel>,
    phone: Arc<RecordingChannel>,
    taxes_id: String,
    visa_id: String,
    launch_id: String,
    plants_id: String,
    _directory: tempfile::TempDir,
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
    let base_url = format!("http://{address}");
    let owner = MnemosyneRestClient::new(&base_url, OWNER_TOKEN).unwrap();

    let create = |title: &str, slug: &str| {
        let client = owner.clone();
        let title = title.to_owned();
        let slug = slug.to_owned();
        async move {
            client
                .create_entry(&CliCreateEntryRequest {
                    entry_type: "project".to_owned(),
                    title: title.clone(),
                    slug: Some(slug),
                    body: format!("{title}."),
                    status: None,
                    sensitive: false,
                    attribution: None,
                    author: None,
                    stale_after: None,
                    fields: BTreeMap::new(),
                    sources: Vec::new(),
                    aliases: Vec::new(),
                    valid_from: None,
                })
                .await
                .unwrap()
                .entry_id
        }
    };

    let taxes_id = create("File taxes", "taxes").await;
    let visa_id = create("Renew visa", "visa").await;
    let launch_id = create("Launch Atlas", "launch-atlas").await;
    let plants_id = create("Water the plants", "water-plants").await;

    let notify_store = mnemosyne_notify::TursoNotifyStore::open(&state.join("notify.turso"))
        .await
        .unwrap();
    let seeded_at = Utc.with_ymd_and_hms(2026, 12, 1, 9, 0, 0).unwrap();
    for (id, title, link, schedule, next_fire_at) in [
        (
            "rem-taxes",
            "File taxes",
            &taxes_id,
            ReminderSchedule::Deadline {
                due: chrono::NaiveDate::from_ymd_opt(2027, 3, 10).unwrap(),
            },
            None,
        ),
        (
            "rem-visa",
            "Renew visa",
            &visa_id,
            ReminderSchedule::Deadline {
                due: chrono::NaiveDate::from_ymd_opt(2027, 3, 12).unwrap(),
            },
            None,
        ),
        (
            "rem-launch",
            "Launch Atlas",
            &launch_id,
            ReminderSchedule::Deadline {
                due: chrono::NaiveDate::from_ymd_opt(2027, 3, 10).unwrap(),
            },
            None,
        ),
        (
            "rem-plants",
            "Water the plants",
            &plants_id,
            ReminderSchedule::Cron {
                cron: "0 9 * * SAT".parse().unwrap(),
                timezone: chrono_tz::Tz::UTC,
            },
            Some(Utc.with_ymd_and_hms(2026, 12, 5, 9, 0, 0).unwrap()),
        ),
    ] {
        use mnemosyne_notify::NotifyStorage as _;
        notify_store
            .put_set_reminder(&ManualReminder {
                reminder_id: id.to_owned(),
                message: title.to_owned(),
                entry_path: Some(link.clone()),
                schedule,
                channels: BTreeSet::new(),
                state: ManualReminderState::Active,
                next_fire_at,
                created_at: seeded_at,
            })
            .await
            .unwrap();
    }

    TestServer {
        base_url,
        service,
        journal,
        phone,
        taxes_id,
        visa_id,
        launch_id,
        plants_id,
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

    // Tick on Mar 9, 10:00 UTC: one day ahead of taxes and the launch.
    let first_tick = Utc.with_ymd_and_hms(2027, 3, 9, 10, 0, 0).unwrap();
    let report = server.service.run_reminder_tick(first_tick).await.unwrap();
    assert_eq!(report.new_reminders, 3);
    assert_eq!(report.delivery.delivered, 2);
    let mut expected = vec![
        (server.launch_id.clone(), "before-1".to_owned()),
        (server.taxes_id.clone(), "before-1".to_owned()),
    ];
    expected.sort();
    assert_eq!(delivered_slots(&server.journal), expected);

    let again = server.service.run_reminder_tick(first_tick).await.unwrap();
    assert_eq!(again.new_reminders, 0);
    assert_eq!(again.delivery.delivered, 0);

    // Taxes are done: its notice marked done ends the deadline.
    let feed = owner.list_reminders(CliPage::default()).await.unwrap();
    let taxes_notice = feed
        .reminders
        .iter()
        .find(|record| record.entry_path.as_deref() == Some(server.taxes_id.as_str()))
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
    assert!(deadline_of(&upcoming(&server, "").await, &server.taxes_id).is_none());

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

    // Move reminders to phone, two days ahead, 08:00 in Yerevan.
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
    assert!(view.preference.enabled);
    assert_eq!(view.preference.timezone, "Asia/Yerevan");

    let second_tick = Utc.with_ymd_and_hms(2027, 3, 10, 10, 0, 0).unwrap();
    let report = server.service.run_reminder_tick(second_tick).await.unwrap();
    assert_eq!(report.new_reminders, 2);
    let mut expected_phone = vec![
        (server.launch_id.clone(), "due".to_owned()),
        (server.visa_id.clone(), "before-2".to_owned()),
    ];
    expected_phone.sort();
    assert_eq!(delivered_slots(&server.phone), expected_phone);

    let feed = owner.list_reminders(CliPage::default()).await.unwrap();
    assert_eq!(feed.reminders.len(), 5);
    assert_eq!(feed.reminders[0].deliveries[0].state, "delivered");

    // Overdue until finished.
    let launch_rem_id =
        deadline_of(&upcoming(&server, "").await, &server.launch_id).unwrap()["reminder_id"]
            .as_str()
            .unwrap()
            .to_owned();
    let third_tick = Utc.with_ymd_and_hms(2027, 3, 11, 10, 0, 0).unwrap();
    server.service.run_reminder_tick(third_tick).await.unwrap();
    assert!(
        delivered_slots(&server.phone)
            .contains(&(server.launch_id.clone(), "overdue-0".to_owned()))
    );
    let (status, finished) = rest(
        &server,
        reqwest::Method::POST,
        &format!("/v1/reminders/upcoming/{launch_rem_id}/done"),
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
            .any(|(link, slot)| link == &server.launch_id && slot == "overdue-1")
    );
    let _ = &server.plants_id;
}

#[tokio::test]
async fn deadlines_and_slug_links_work_over_mcp() {
    let server = start().await;
    let today = Utc::now().date_naive();
    let soon = (today + chrono::Duration::days(20)).to_string();

    let set = tool_payload(
        &mcp_tool(
            &server,
            "set_reminder",
            json!({ "message": "Send the report", "due": soon, "link": "visa" }),
        )
        .await,
    );
    assert_eq!(set["repeat"], "deadline");
    assert_eq!(set["due"], soon);
    assert_eq!(set["link"], server.visa_id);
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
            .any(|entry_type| entry_type["name"] == "person" && entry_type["identifiable"] == true),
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
            json!({ "link": server.taxes_id }),
        )
        .await,
    );
    assert_eq!(linked["reminders"].as_array().unwrap().len(), 1, "{linked}");
}
