use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use chrono::{NaiveDate, TimeZone, Utc};
use mnemosyne_notify::{
    ChannelConfig, CommitmentDue, DeliveryChannel, DeliverySettings, DeliveryState, NewLinkCode,
    NotificationPreference, NotifyConfig, NotifyStorage, PreferenceSource, RecordingChannel,
    TursoNotifyStore, WebhookChannel, build_channels, deliver_pending, plan_reminder,
};
use serde_json::Value;

fn commitment(path: &str, due: NaiveDate) -> CommitmentDue {
    CommitmentDue {
        entry_path: path.to_owned(),
        title: format!("Title of {path}"),
        due,
    }
}

async fn open_store() -> TursoNotifyStore {
    let store = TursoNotifyStore::open_in_memory().await.unwrap();
    store.migrate().await.unwrap();
    store.migrate().await.unwrap();
    store
}

#[tokio::test]
async fn config_seeds_the_preference_until_the_owner_sets_one() {
    let directory = tempfile::tempdir().unwrap();
    let store = TursoNotifyStore::open(&directory.path().join("state/notify.turso"))
        .await
        .unwrap();
    store.migrate().await.unwrap();
    assert!(store.get_preference().await.unwrap().is_none());

    let from_config = NotificationPreference {
        lead_days: mnemosyne_notify::LeadDays::new([2]).unwrap(),
        ..NotificationPreference::default()
    };
    store.seed_preference(&from_config).await.unwrap();
    let stored = store.get_preference().await.unwrap().unwrap();
    assert_eq!(stored.source, PreferenceSource::Config);
    assert_eq!(stored.preference, from_config);

    let changed_config = NotificationPreference {
        lead_days: mnemosyne_notify::LeadDays::new([5]).unwrap(),
        ..from_config.clone()
    };
    store.seed_preference(&changed_config).await.unwrap();
    assert_eq!(
        store.get_preference().await.unwrap().unwrap().preference,
        changed_config,
        "config changes apply while the user has not set anything"
    );

    let from_user = NotificationPreference {
        enabled: false,
        ..from_config.clone()
    };
    store.set_preference(&from_user).await.unwrap();
    store.seed_preference(&changed_config).await.unwrap();
    let stored = store.get_preference().await.unwrap().unwrap();
    assert_eq!(stored.source, PreferenceSource::User);
    assert_eq!(
        stored.preference, from_user,
        "user setting survives a restart"
    );
}

#[tokio::test]
async fn events_fire_once_and_failed_deliveries_retry_until_abandoned() {
    let store = open_store().await;
    let preference = NotificationPreference::default();
    let now = Utc.with_ymd_and_hms(2027, 3, 9, 10, 0, 0).unwrap();
    let due = NaiveDate::from_ymd_opt(2027, 3, 10).unwrap();
    let event = plan_reminder(&commitment("commitments/taxes.md", due), &preference, now).unwrap();

    let channel_names = vec!["flaky".to_owned(), "gone".to_owned(), "steady".to_owned()];
    assert!(store.record_event(&event, &channel_names).await.unwrap());
    assert!(!store.record_event(&event, &channel_names).await.unwrap());

    let flaky = Arc::new(RecordingChannel::new("flaky"));
    let steady = Arc::new(RecordingChannel::new("steady"));
    flaky.fail_next(1);
    let channels: BTreeMap<String, Arc<dyn DeliveryChannel>> = BTreeMap::from([
        (
            "flaky".to_owned(),
            flaky.clone() as Arc<dyn DeliveryChannel>,
        ),
        (
            "steady".to_owned(),
            steady.clone() as Arc<dyn DeliveryChannel>,
        ),
    ]);
    let settings = DeliverySettings {
        max_attempts: 3,
        max_delivery_age_hours: 24,
    };

    let first = deliver_pending(&store, &channels, settings, now)
        .await
        .unwrap();
    assert_eq!((first.delivered, first.failed, first.abandoned), (1, 1, 1));
    let second = deliver_pending(&store, &channels, settings, now)
        .await
        .unwrap();
    assert_eq!(
        (second.delivered, second.failed, second.abandoned),
        (1, 0, 0)
    );
    let third = deliver_pending(&store, &channels, settings, now)
        .await
        .unwrap();
    assert_eq!(third.delivered + third.failed + third.abandoned, 0);
    assert_eq!(flaky.delivered(), std::slice::from_ref(&event));
    assert_eq!(steady.delivered(), std::slice::from_ref(&event));

    let records = store.list_reminders(10).await.unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].event, event);
    let states: Vec<_> = records[0]
        .deliveries
        .iter()
        .map(|status| (status.channel.as_str(), status.state, status.attempts))
        .collect();
    assert_eq!(
        states,
        [
            ("flaky", DeliveryState::Delivered, 2),
            ("gone", DeliveryState::Abandoned, 1),
            ("steady", DeliveryState::Delivered, 1),
        ]
    );
    assert!(
        records[0].deliveries[1]
            .last_error
            .as_deref()
            .unwrap()
            .contains("not configured")
    );

    let stubborn_event =
        plan_reminder(&commitment("commitments/visa.md", due), &preference, now).unwrap();
    store
        .record_event(&stubborn_event, &["flaky".to_owned()])
        .await
        .unwrap();
    flaky.fail_next(10);
    for _ in 0..2 {
        let report = deliver_pending(&store, &channels, settings, now)
            .await
            .unwrap();
        assert_eq!(report.failed, 1);
    }
    let last = deliver_pending(&store, &channels, settings, now)
        .await
        .unwrap();
    assert_eq!(last.abandoned, 1);
    assert!(store.pending_deliveries(3).await.unwrap().is_empty());
}

#[tokio::test]
async fn old_reminders_are_abandoned_and_forget_erases_an_entry() {
    let store = open_store().await;
    let preference = NotificationPreference::default();
    let planned_at = Utc.with_ymd_and_hms(2027, 3, 9, 10, 0, 0).unwrap();
    let due = NaiveDate::from_ymd_opt(2027, 3, 10).unwrap();
    let event = plan_reminder(
        &commitment("commitments/taxes.md", due),
        &preference,
        planned_at,
    )
    .unwrap();
    store
        .record_event(&event, &["steady".to_owned()])
        .await
        .unwrap();

    let steady = Arc::new(RecordingChannel::new("steady"));
    let channels: BTreeMap<String, Arc<dyn DeliveryChannel>> = BTreeMap::from([(
        "steady".to_owned(),
        steady.clone() as Arc<dyn DeliveryChannel>,
    )]);
    let two_days_later = planned_at + chrono::Duration::days(2);
    let report = deliver_pending(
        &store,
        &channels,
        DeliverySettings::default(),
        two_days_later,
    )
    .await
    .unwrap();
    assert_eq!(report.abandoned, 1);
    assert!(steady.delivered().is_empty());

    let removed = store.forget_entry("commitments/taxes.md").await.unwrap();
    assert_eq!(removed, 1);
    assert!(store.list_reminders(10).await.unwrap().is_empty());
    assert!(
        store.record_event(&event, &[]).await.unwrap(),
        "a forgotten event id is free again"
    );
}

type ReceivedWebhook = (Option<String>, Value);

#[derive(Clone, Default)]
struct WebhookLog {
    requests: Arc<Mutex<Vec<ReceivedWebhook>>>,
}

async fn receive_webhook(
    State(log): State<WebhookLog>,
    headers: HeaderMap,
    body: axum::Json<Value>,
) -> StatusCode {
    let authorization = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let failing = body.0["event"]["entry_path"] == "commitments/broken.md";
    log.requests.lock().unwrap().push((authorization, body.0));
    if failing {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::NO_CONTENT
    }
}

#[tokio::test]
async fn webhook_channel_posts_the_event_with_a_bearer_token() {
    let log = WebhookLog::default();
    let app = Router::new()
        .route("/hook", post(receive_webhook))
        .with_state(log.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let webhook = WebhookChannel::new(
        "phone",
        format!("http://{address}/hook"),
        Some("hook-secret".to_owned()),
        Duration::from_secs(5),
    )
    .unwrap();
    let preference = NotificationPreference::default();
    let now = Utc.with_ymd_and_hms(2027, 3, 10, 10, 0, 0).unwrap();
    let due = NaiveDate::from_ymd_opt(2027, 3, 10).unwrap();
    let event = plan_reminder(&commitment("commitments/taxes.md", due), &preference, now).unwrap();
    webhook.deliver(&event).await.unwrap();

    let broken =
        plan_reminder(&commitment("commitments/broken.md", due), &preference, now).unwrap();
    let error = webhook.deliver(&broken).await.unwrap_err().to_string();
    assert!(error.contains("503"), "{error}");

    let requests = log.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].0.as_deref(), Some("Bearer hook-secret"));
    assert_eq!(requests[0].1["event"]["kind"], "due_today");
    assert!(requests[0].1["event"].get("principal_id").is_none());
    assert_eq!(
        requests[0].1["message"],
        "Due today (2027-03-10): Title of commitments/taxes.md [commitments/taxes.md]"
    );

    assert!(WebhookChannel::new("bad", "ftp://x", None, Duration::from_secs(1)).is_err());
}

#[test]
fn notify_config_parses_channels_and_preferences() {
    let config: NotifyConfig = toml::from_str(
        r#"
        db_path = "/var/lib/mnemosyne/notify.turso"
        tick_seconds = 60

        [[channels]]
        name = "journal"
        kind = "log"

        [[channels]]
        name = "phone"
        kind = "webhook"
        url = "https://ntfy.example/reminders"

        [preference]
        channels = ["phone"]
        lead_days = [3, 1]
        deliver_at = "08:30"
        timezone = "Asia/Yerevan"
        "#,
    )
    .unwrap();
    assert_eq!(config.tick_seconds, 60);
    assert_eq!(config.delivery_settings().max_attempts, 5);
    let channels = build_channels(&config.channels).unwrap();
    assert_eq!(channels.keys().collect::<Vec<_>>(), ["journal", "phone"]);
    assert_eq!(config.preference.unwrap().lead_days.days(), [3, 1]);

    let duplicate: Vec<ChannelConfig> = toml::from_str::<NotifyConfig>(
        "[[channels]]\nname = \"a\"\nkind = \"log\"\n[[channels]]\nname = \"a\"\nkind = \"log\"",
    )
    .unwrap()
    .channels;
    assert!(build_channels(&duplicate).is_err());
    let missing_url =
        toml::from_str::<NotifyConfig>("[[channels]]\nname = \"w\"\nkind = \"webhook\"")
            .unwrap()
            .channels;
    assert!(build_channels(&missing_url).is_err());
    assert!(toml::from_str::<NotifyConfig>("tick = 5").is_err());
}

#[tokio::test]
async fn a_link_code_works_once_and_only_before_it_expires() {
    let store = open_store().await;
    // Creating a code prunes ones long expired by the real clock, so the test
    // follows it too.
    let now = Utc::now();
    let code = |hash: &str, lifetime_minutes: i64| NewLinkCode {
        code_hash: hash.to_owned(),
        expires_at: now + chrono::Duration::minutes(lifetime_minutes),
    };
    store.create_link_code(&code("fresh", 10)).await.unwrap();
    store.create_link_code(&code("short", 1)).await.unwrap();

    assert!(!store.redeem_link_code("unknown", now).await.unwrap());
    assert!(store.redeem_link_code("fresh", now).await.unwrap());
    assert!(
        !store.redeem_link_code("fresh", now).await.unwrap(),
        "a code works once"
    );
    let later = now + chrono::Duration::minutes(2);
    assert!(
        !store.redeem_link_code("short", later).await.unwrap(),
        "an expired code does not work"
    );
}

#[tokio::test]
async fn moved_entries_keep_their_reminders() {
    let store = open_store().await;
    let preference = NotificationPreference::default();
    let now = Utc.with_ymd_and_hms(2027, 3, 9, 10, 0, 0).unwrap();
    let due = NaiveDate::from_ymd_opt(2027, 3, 10).unwrap();
    let event = plan_reminder(&commitment("commitments/taxes.md", due), &preference, now).unwrap();
    assert!(
        store
            .record_event(&event, &["log".to_owned()])
            .await
            .unwrap()
    );

    // Moved to another path: planning there finds the reminder already sent.
    let moved = store
        .move_reminders("commitments/taxes.md", "money/taxes.md")
        .await
        .unwrap();
    assert_eq!(moved, 1);
    let again = plan_reminder(&commitment("money/taxes.md", due), &preference, now).unwrap();
    assert!(
        !store
            .record_event(&again, &["log".to_owned()])
            .await
            .unwrap(),
        "not sent twice"
    );
    let records = store.list_reminders(10).await.unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].event.entry_path.as_deref(),
        Some("money/taxes.md")
    );
    assert_eq!(records[0].deliveries.len(), 1, "the delivery moved along");
}

#[tokio::test]
async fn reminders_of_several_users_become_the_owner_s() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("notify.turso");
    let due = NaiveDate::from_ymd_opt(2027, 3, 10).unwrap();
    {
        // The tables and records an older server left behind.
        let database = turso::Builder::new_local(path.to_str().unwrap())
            .build()
            .await
            .unwrap();
        let connection = database.connect().unwrap();
        let mut script = String::from(
            "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL);
             INSERT INTO schema_migrations VALUES (3, 'then'), (7, 'then'), (8, 'then');",
        );
        for old in [
            include_str!("../../../migrations/0003_reminders.sql"),
            include_str!("../../../migrations/0007_link_codes.sql"),
            include_str!("../../../migrations/0008_set_reminders.sql"),
        ] {
            script.push_str(old);
        }
        let event = serde_json::json!({
            "event_id": "old-id", "principal_id": "owner", "space_id": "private",
            "entry_path": "commitments/taxes.md", "title": "Taxes", "due": "2027-03-10",
            "kind": "upcoming", "days_until_due": 1, "slot": "before-1",
            "scheduled_for": "2027-03-09", "created_at": "2027-03-09T10:00:00Z"
        });
        let reminder = serde_json::json!({
            "reminder_id": "oven", "principal_id": "owner", "created_by": "owner",
            "message": "Check the oven", "space_id": "private",
            "schedule": {"repeat": "once", "at": "2027-03-09T10:00:00Z"},
            "state": "active", "next_fire_at": "2027-03-09T10:00:00Z",
            "created_at": "2027-03-09T09:00:00Z"
        });
        script.push_str(&format!(
            "INSERT INTO notification_preferences VALUES
                ('owner', '{{\"principal_id\":\"owner\",\"lead_days\":[2],\"spaces\":[\"private\"]}}', 'user', '2027-01-02T00:00:00Z'),
                ('agent', '{{\"principal_id\":\"agent\",\"lead_days\":[9]}}', 'config', '2027-01-03T00:00:00Z');
             INSERT INTO reminder_events VALUES ('old-id', 'owner', 'private', 'commitments/taxes.md', '{event}', '2027-03-09T10:00:00Z');
             INSERT INTO reminder_deliveries VALUES ('old-id', 'log', 'delivered', 1, NULL, '2027-03-09T10:00:00Z');
             INSERT INTO set_reminders VALUES ('oven', 'owner', '{reminder}', 'active', '2027-03-09T10:00:00Z', '2027-03-09T09:00:00Z');"
        ));
        for statement in script
            .lines()
            .filter(|line| !line.trim_start().starts_with("--"))
            .collect::<Vec<_>>()
            .join("\n")
            .split(';')
            .map(str::trim)
            .filter(|statement| !statement.is_empty())
        {
            connection.execute(statement, ()).await.unwrap();
        }
    }

    let store = TursoNotifyStore::open(&path).await.unwrap();
    store.migrate().await.unwrap();
    store.migrate().await.unwrap();

    let stored = store.get_preference().await.unwrap().unwrap();
    assert_eq!(
        stored.source,
        PreferenceSource::User,
        "the owner's own wins"
    );
    assert_eq!(stored.preference.lead_days.days(), [2]);

    // The reminder already sent keeps its delivery and is not sent again.
    let now = Utc.with_ymd_and_hms(2027, 3, 9, 10, 0, 0).unwrap();
    let planned = plan_reminder(
        &commitment("commitments/taxes.md", due),
        &NotificationPreference::default(),
        now,
    )
    .unwrap();
    assert!(!store.record_event(&planned, &[]).await.unwrap());
    let records = store.list_reminders(10).await.unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].event.event_id, planned.event_id);
    assert_eq!(records[0].deliveries[0].state, DeliveryState::Delivered);

    let reminders = store.list_set_reminders(false).await.unwrap();
    assert_eq!(reminders.len(), 1);
    assert_eq!(reminders[0].message, "Check the oven");
}

#[tokio::test]
async fn set_reminders_fire_once_and_events_can_be_done_and_pruned() {
    use mnemosyne_notify::{ManualReminder, ManualReminderState, ReminderSchedule, manual_event};
    let store = open_store().await;
    let at = Utc.with_ymd_and_hms(2027, 3, 9, 10, 0, 0).unwrap();
    let reminder = ManualReminder {
        reminder_id: "oven".to_owned(),
        message: "Check the oven".to_owned(),
        entry_path: None,
        schedule: ReminderSchedule::Once { at },
        channels: Default::default(),
        state: ManualReminderState::Active,
        next_fire_at: Some(at),
        created_at: at - chrono::Duration::minutes(10),
    };
    store.put_set_reminder(&reminder).await.unwrap();
    assert_eq!(store.next_set_reminder_at().await.unwrap(), Some(at));
    assert!(
        store
            .due_set_reminders(at - chrono::Duration::seconds(1))
            .await
            .unwrap()
            .is_empty()
    );
    let due = store.due_set_reminders(at).await.unwrap();
    assert_eq!(due.len(), 1);

    let event = manual_event(&due[0], at, chrono_tz::Tz::UTC, at);
    assert!(
        store
            .record_event(&event, &["log".to_owned()])
            .await
            .unwrap()
    );
    assert!(
        !store
            .record_event(&event, &["log".to_owned()])
            .await
            .unwrap(),
        "once"
    );
    let mut finished = due[0].clone();
    finished.state = ManualReminderState::Finished;
    finished.next_fire_at = None;
    store.put_set_reminder(&finished).await.unwrap();
    assert!(store.due_set_reminders(at).await.unwrap().is_empty());
    assert_eq!(store.list_set_reminders(false).await.unwrap().len(), 0);
    assert_eq!(store.list_set_reminders(true).await.unwrap().len(), 1);

    // Done: no more deliveries are owed.
    assert!(store.mark_event_done(&event.event_id, at).await.unwrap());
    let record = store.get_event(&event.event_id).await.unwrap().unwrap();
    assert_eq!(record.event.done_at, Some(at));
    assert!(record.deliveries.is_empty());
    assert!(!store.mark_event_done("nope", at).await.unwrap());

    // Pruning forgets old events and finished reminders.
    assert!(store.prune(at + chrono::Duration::days(91)).await.unwrap() >= 2);
    assert!(store.get_event(&event.event_id).await.unwrap().is_none());
    assert!(store.get_set_reminder("oven").await.unwrap().is_none());
}
