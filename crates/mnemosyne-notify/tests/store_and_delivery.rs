use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use chrono::{NaiveDate, TimeZone, Utc};
use mnemosyne_core::SpaceId;
use mnemosyne_notify::{
    ChannelConfig, CommitmentDue, DeliveryChannel, DeliverySettings, DeliveryState, NewLinkCode,
    NotificationPreference, NotifyConfig, NotifyStorage, PreferenceSource, RecordingChannel,
    TursoNotifyStore, WebhookChannel, build_channels, deliver_pending, plan_reminder,
};
use serde_json::Value;

fn commitment(path: &str, due: NaiveDate) -> CommitmentDue {
    CommitmentDue {
        space_id: SpaceId::new("private").unwrap(),
        entry_path: path.to_owned(),
        title: format!("Title of {path}"),
        due,
        assignee: None,
    }
}

async fn open_store() -> TursoNotifyStore {
    let store = TursoNotifyStore::open_in_memory().await.unwrap();
    store.migrate().await.unwrap();
    store.migrate().await.unwrap();
    store
}

#[tokio::test]
async fn config_seeds_preferences_until_the_user_sets_one() {
    let directory = tempfile::tempdir().unwrap();
    let store = TursoNotifyStore::open(&directory.path().join("state/notify.turso"))
        .await
        .unwrap();
    store.migrate().await.unwrap();

    let from_config = NotificationPreference {
        lead_days: mnemosyne_notify::LeadDays::new([2]).unwrap(),
        ..NotificationPreference::new("alice")
    };
    store.seed_preference(&from_config).await.unwrap();
    let stored = store.get_preference("alice").await.unwrap().unwrap();
    assert_eq!(stored.source, PreferenceSource::Config);
    assert_eq!(stored.preference, from_config);

    let changed_config = NotificationPreference {
        lead_days: mnemosyne_notify::LeadDays::new([5]).unwrap(),
        ..from_config.clone()
    };
    store.seed_preference(&changed_config).await.unwrap();
    assert_eq!(
        store
            .get_preference("alice")
            .await
            .unwrap()
            .unwrap()
            .preference,
        changed_config,
        "config changes apply while the user has not set anything"
    );

    let from_user = NotificationPreference {
        enabled: false,
        ..from_config.clone()
    };
    store.set_preference(&from_user).await.unwrap();
    store.seed_preference(&changed_config).await.unwrap();
    let stored = store.get_preference("alice").await.unwrap().unwrap();
    assert_eq!(stored.source, PreferenceSource::User);
    assert_eq!(
        stored.preference, from_user,
        "user setting survives a restart"
    );

    store
        .seed_preference(&NotificationPreference::new("bob"))
        .await
        .unwrap();
    let all = store.list_preferences().await.unwrap();
    let ids: Vec<_> = all
        .iter()
        .map(|stored| stored.preference.principal_id.as_str())
        .collect();
    assert_eq!(ids, ["alice", "bob"]);
    assert!(store.get_preference("carol").await.unwrap().is_none());
}

#[tokio::test]
async fn events_fire_once_and_failed_deliveries_retry_until_abandoned() {
    let store = open_store().await;
    let preference = NotificationPreference::new("alice");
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

    let records = store.list_reminders("alice", 10).await.unwrap();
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
    let preference = NotificationPreference::new("alice");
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

    let removed = store
        .forget_entry(&SpaceId::new("private").unwrap(), "commitments/taxes.md")
        .await
        .unwrap();
    assert_eq!(removed, 1);
    assert!(store.list_reminders("alice", 10).await.unwrap().is_empty());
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
    let preference = NotificationPreference::new("alice");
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
    assert_eq!(requests[0].1["event"]["principal_id"], "alice");
    assert_eq!(
        requests[0].1["message"],
        "Due today (2027-03-10): Title of commitments/taxes.md [private/commitments/taxes.md]"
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

        [[preferences]]
        principal = "alice"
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
    assert_eq!(config.preferences[0].principal_id, "alice");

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
        principal_id: "alice".to_owned(),
        scope_json: "{\"scope\":1}".to_owned(),
        expires_at: now + chrono::Duration::minutes(lifetime_minutes),
    };
    store.create_link_code(&code("fresh", 10)).await.unwrap();
    store.create_link_code(&code("short", 1)).await.unwrap();

    assert!(
        store
            .redeem_link_code("unknown", now)
            .await
            .unwrap()
            .is_none()
    );
    let redeemed = store.redeem_link_code("fresh", now).await.unwrap().unwrap();
    assert_eq!(redeemed.principal_id, "alice");
    assert_eq!(redeemed.scope_json, "{\"scope\":1}");
    assert!(
        store
            .redeem_link_code("fresh", now)
            .await
            .unwrap()
            .is_none(),
        "a code works once"
    );
    let later = now + chrono::Duration::minutes(2);
    assert!(
        store
            .redeem_link_code("short", later)
            .await
            .unwrap()
            .is_none(),
        "an expired code does not work"
    );
}

#[tokio::test]
async fn moved_and_renamed_entries_keep_their_reminders() {
    let store = open_store().await;
    let mut preference = NotificationPreference::new("alice");
    preference.spaces.insert(SpaceId::new("private").unwrap());
    store.set_preference(&preference).await.unwrap();
    let now = Utc.with_ymd_and_hms(2027, 3, 9, 10, 0, 0).unwrap();
    let due = NaiveDate::from_ymd_opt(2027, 3, 10).unwrap();
    let event = plan_reminder(&commitment("commitments/taxes.md", due), &preference, now).unwrap();
    assert!(
        store
            .record_event(&event, &["log".to_owned()])
            .await
            .unwrap()
    );

    // Moved to another space: planning there finds the reminder already sent.
    let family = SpaceId::new("family").unwrap();
    let private = SpaceId::new("private").unwrap();
    let moved = store
        .move_reminders(
            (&private, "commitments/taxes.md"),
            (&family, "commitments/taxes.md"),
        )
        .await
        .unwrap();
    assert_eq!(moved, 1);
    let mut there = commitment("commitments/taxes.md", due);
    there.space_id = family.clone();
    let everywhere = NotificationPreference::new("alice");
    let again = plan_reminder(&there, &everywhere, now).unwrap();
    assert!(
        !store
            .record_event(&again, &["log".to_owned()])
            .await
            .unwrap(),
        "not sent twice"
    );
    let records = store.list_reminders("alice", 10).await.unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].event.space_id.as_ref(), Some(&family));
    assert_eq!(records[0].deliveries.len(), 1, "the delivery moved along");

    // A renamed space keeps its reminders and the settings that name it.
    let household = SpaceId::new("household").unwrap();
    assert_eq!(store.rename_space(&family, &household).await.unwrap(), 1);
    assert_eq!(store.rename_space(&private, &household).await.unwrap(), 0);
    let stored = store.get_preference("alice").await.unwrap().unwrap();
    assert!(stored.preference.spaces.contains(&household));
    assert!(!stored.preference.spaces.contains(&private));
}

#[tokio::test]
async fn set_reminders_fire_once_and_events_can_be_done_and_pruned() {
    use mnemosyne_notify::{ManualReminder, ManualReminderState, ReminderSchedule, manual_event};
    let store = open_store().await;
    let at = Utc.with_ymd_and_hms(2027, 3, 9, 10, 0, 0).unwrap();
    let reminder = ManualReminder {
        reminder_id: "oven".to_owned(),
        principal_id: "alice".to_owned(),
        created_by: "alice".to_owned(),
        message: "Check the oven".to_owned(),
        space_id: None,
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
    assert_eq!(
        store
            .list_set_reminders("alice", false)
            .await
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        store.list_set_reminders("alice", true).await.unwrap().len(),
        1
    );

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
