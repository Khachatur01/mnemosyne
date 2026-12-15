use std::path::Path;

use chrono::{DateTime, Utc};
use mnemosyne_core::SpaceId;
use tokio::sync::Mutex;
use turso::{Builder, Connection, Database, Value};

use crate::error::NotifyError;
use crate::model::{
    DeliveryState, DeliveryStatus, ManualReminder, NewLinkCode, NotificationPreference,
    NotifyFuture, PendingDelivery, PreferenceSource, RedeemedLinkCode, ReminderEvent,
    ReminderRecord, StoredPreference,
};
use crate::planner::event_id;

const MIGRATIONS: &[(i64, &str)] = &[
    (3, include_str!("../../../migrations/0003_reminders.sql")),
    (7, include_str!("../../../migrations/0007_link_codes.sql")),
    (
        8,
        include_str!("../../../migrations/0008_set_reminders.sql"),
    ),
];

/// Storage for preferences, emitted reminder events and their deliveries.
pub trait NotifyStorage: Send + Sync {
    fn migrate(&self) -> NotifyFuture<'_, ()>;

    /// Stores a preference from config unless the user has set their own.
    fn seed_preference<'a>(
        &'a self,
        preference: &'a NotificationPreference,
    ) -> NotifyFuture<'a, ()>;

    /// Stores a preference the user set; it wins over config from then on.
    fn set_preference<'a>(&'a self, preference: &'a NotificationPreference)
    -> NotifyFuture<'a, ()>;

    fn get_preference<'a>(
        &'a self,
        principal_id: &'a str,
    ) -> NotifyFuture<'a, Option<StoredPreference>>;

    fn list_preferences(&self) -> NotifyFuture<'_, Vec<StoredPreference>>;

    /// Moves the reminders recorded for an entry to its new place, so the
    /// planner knows what was already sent there. Returns how many moved.
    fn move_reminders<'a>(
        &'a self,
        from: (&'a SpaceId, &'a str),
        to: (&'a SpaceId, &'a str),
    ) -> NotifyFuture<'a, usize>;

    /// Renames a space in recorded reminders and in reminder settings that
    /// name it. Returns how many reminders moved.
    fn rename_space<'a>(&'a self, old: &'a SpaceId, new: &'a SpaceId) -> NotifyFuture<'a, usize>;

    /// Stores a set reminder, new or changed.
    fn put_set_reminder<'a>(&'a self, reminder: &'a ManualReminder) -> NotifyFuture<'a, ()>;

    fn get_set_reminder<'a>(
        &'a self,
        reminder_id: &'a str,
    ) -> NotifyFuture<'a, Option<ManualReminder>>;

    /// A person's set reminders, active ones first by next firing.
    fn list_set_reminders<'a>(
        &'a self,
        principal_id: &'a str,
        include_inactive: bool,
    ) -> NotifyFuture<'a, Vec<ManualReminder>>;

    /// Active set reminders due at or before `now`.
    fn due_set_reminders(&self, now: DateTime<Utc>) -> NotifyFuture<'_, Vec<ManualReminder>>;

    /// The earliest next firing of any active set reminder.
    fn next_set_reminder_at(&self) -> NotifyFuture<'_, Option<DateTime<Utc>>>;

    fn get_event<'a>(&'a self, event_id: &'a str) -> NotifyFuture<'a, Option<ReminderRecord>>;

    /// Marks an event done; deliveries not yet made are dropped. Returns
    /// `false` when there is no such event.
    fn mark_event_done<'a>(
        &'a self,
        event_id: &'a str,
        at: DateTime<Utc>,
    ) -> NotifyFuture<'a, bool>;

    /// Forgets events created before `before`, and set reminders that
    /// stopped before it. Returns how many records went.
    fn prune(&self, before: DateTime<Utc>) -> NotifyFuture<'_, usize>;

    /// Records an event with a pending delivery per channel. Returns `false`
    /// (and changes nothing) when an event with this id already exists.
    fn record_event<'a>(
        &'a self,
        event: &'a ReminderEvent,
        channels: &'a [String],
    ) -> NotifyFuture<'a, bool>;

    /// Deliveries still owed (pending or failed with attempts left), oldest first.
    fn pending_deliveries(&self, max_attempts: u32) -> NotifyFuture<'_, Vec<PendingDelivery>>;

    fn update_delivery<'a>(
        &'a self,
        event_id: &'a str,
        channel: &'a str,
        state: DeliveryState,
        attempts: u32,
        last_error: Option<&'a str>,
    ) -> NotifyFuture<'a, ()>;

    /// The recipient's newest reminders first, with delivery outcomes.
    fn list_reminders<'a>(
        &'a self,
        principal_id: &'a str,
        limit: usize,
    ) -> NotifyFuture<'a, Vec<ReminderRecord>>;

    /// Erases every reminder about one entry (part of a hard forget).
    fn forget_entry<'a>(
        &'a self,
        space_id: &'a SpaceId,
        entry_path: &'a str,
    ) -> NotifyFuture<'a, u64>;

    /// Stores a one-time link code (by hash) and drops expired ones.
    fn create_link_code<'a>(&'a self, code: &'a NewLinkCode) -> NotifyFuture<'a, ()>;

    /// Uses up a link code: `Some` once if the hash is known, unused and
    /// unexpired at `now`, otherwise `None`.
    fn redeem_link_code<'a>(
        &'a self,
        code_hash: &'a str,
        now: DateTime<Utc>,
    ) -> NotifyFuture<'a, Option<RedeemedLinkCode>>;
}

/// Turso-backed [`NotifyStorage`] in its own database file.
pub struct TursoNotifyStore {
    _database: Database,
    connection: Mutex<Connection>,
}

impl TursoNotifyStore {
    async fn set_reminders_where(
        &self,
        filter: &str,
        parameters: Vec<Value>,
    ) -> Result<Vec<ManualReminder>, NotifyError> {
        let connection = self.connection.lock().await;
        let mut rows = connection
            .query(
                &format!(
                    "SELECT reminder_json FROM set_reminders WHERE {filter}
                     ORDER BY state = 'active' DESC, next_fire_at, created_at"
                ),
                parameters,
            )
            .await?;
        let mut reminders = Vec::new();
        while let Some(row) = rows.next().await? {
            reminders.push(serde_json::from_str(&row.get::<String>(0)?)?);
        }
        Ok(reminders)
    }

    /// Gives recorded events of a space (or one entry of it) their new space
    /// and path, under the ids the planner computes for the new place.
    async fn rekey_events(
        &self,
        space: &SpaceId,
        path: Option<&str>,
        new_space: &SpaceId,
        new_path: Option<&str>,
    ) -> Result<usize, NotifyError> {
        let connection = self.connection.lock().await;
        let mut rows = connection
            .query(
                "SELECT event_id, event_json FROM reminder_events
                 WHERE space_id = ?1 AND (?2 IS NULL OR entry_path = ?2)",
                [
                    Value::Text(space.as_str().to_owned()),
                    path.map_or(Value::Null, |path| Value::Text(path.to_owned())),
                ],
            )
            .await?;
        let mut events = Vec::new();
        while let Some(row) = rows.next().await? {
            let old_id: String = row.get(0)?;
            let event: ReminderEvent = serde_json::from_str(&row.get::<String>(1)?)?;
            events.push((old_id, event));
        }
        drop(rows);
        let mut moved = 0;
        for (old_id, mut event) in events {
            event.space_id = Some(new_space.clone());
            if let Some(new_path) = new_path {
                event.entry_path = Some(new_path.to_owned());
            }
            event.event_id = event_id(&event);
            let mut existing = connection
                .query(
                    "SELECT 1 FROM reminder_events WHERE event_id = ?1",
                    [Value::Text(event.event_id.clone())],
                )
                .await?;
            let already_there = existing.next().await?.is_some();
            drop(existing);
            if already_there {
                // The new place already has this reminder: the old record goes.
                for statement in [
                    "DELETE FROM reminder_deliveries WHERE event_id = ?1",
                    "DELETE FROM reminder_events WHERE event_id = ?1",
                ] {
                    connection
                        .execute(statement, [Value::Text(old_id.clone())])
                        .await?;
                }
                continue;
            }
            connection
                .execute(
                    "UPDATE reminder_events
                     SET event_id = ?2, space_id = ?3, entry_path = ?4, event_json = ?5
                     WHERE event_id = ?1",
                    [
                        Value::Text(old_id.clone()),
                        Value::Text(event.event_id.clone()),
                        Value::Text(stored_space(&event)),
                        Value::Text(stored_path(&event)),
                        Value::Text(serde_json::to_string(&event)?),
                    ],
                )
                .await?;
            connection
                .execute(
                    "UPDATE reminder_deliveries SET event_id = ?2 WHERE event_id = ?1",
                    [Value::Text(old_id), Value::Text(event.event_id.clone())],
                )
                .await?;
            moved += 1;
        }
        Ok(moved)
    }

    pub async fn open(path: &Path) -> Result<Self, NotifyError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        Self::open_location(&path.to_string_lossy()).await
    }

    pub async fn open_in_memory() -> Result<Self, NotifyError> {
        Self::open_location(":memory:").await
    }

    async fn open_location(location: &str) -> Result<Self, NotifyError> {
        let database = Builder::new_local(location).build().await?;
        let connection = database.connect()?;
        Ok(Self {
            _database: database,
            connection: Mutex::new(connection),
        })
    }

    async fn migrate_inner(&self) -> Result<(), NotifyError> {
        let connection = self.connection.lock().await;
        connection
            .execute(
                "CREATE TABLE IF NOT EXISTS schema_migrations (
                    version INTEGER PRIMARY KEY,
                    applied_at TEXT NOT NULL
                )",
                (),
            )
            .await?;
        for &(version, sql) in MIGRATIONS {
            let mut rows = connection
                .query(
                    "SELECT version FROM schema_migrations WHERE version = ?1",
                    [Value::Integer(version)],
                )
                .await?;
            if rows.next().await?.is_some() {
                continue;
            }
            execute_sql_script(&connection, sql).await?;
            connection
                .execute(
                    "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
                    [
                        Value::Integer(version),
                        Value::Text(Utc::now().to_rfc3339()),
                    ],
                )
                .await?;
        }
        Ok(())
    }

    async fn write_preference(
        &self,
        preference: &NotificationPreference,
        source: PreferenceSource,
    ) -> Result<(), NotifyError> {
        let preference_json = serde_json::to_string(preference)?;
        let connection = self.connection.lock().await;
        if source == PreferenceSource::Config {
            let mut rows = connection
                .query(
                    "SELECT source FROM notification_preferences WHERE principal_id = ?1",
                    [Value::Text(preference.principal_id.clone())],
                )
                .await?;
            if let Some(row) = rows.next().await? {
                let existing: String = row.get(0)?;
                if existing.parse::<PreferenceSource>()? == PreferenceSource::User {
                    return Ok(());
                }
            }
        }
        connection
            .execute(
                "INSERT INTO notification_preferences
                    (principal_id, preference_json, source, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(principal_id) DO UPDATE SET
                    preference_json = excluded.preference_json,
                    source = excluded.source,
                    updated_at = excluded.updated_at",
                [
                    Value::Text(preference.principal_id.clone()),
                    Value::Text(preference_json),
                    Value::Text(source.as_str().to_owned()),
                    Value::Text(Utc::now().to_rfc3339()),
                ],
            )
            .await?;
        Ok(())
    }

    async fn query_preferences(
        &self,
        principal_id: Option<&str>,
    ) -> Result<Vec<StoredPreference>, NotifyError> {
        let connection = self.connection.lock().await;
        let mut rows = match principal_id {
            Some(principal_id) => {
                connection
                    .query(
                        "SELECT preference_json, source, updated_at
                         FROM notification_preferences WHERE principal_id = ?1",
                        [Value::Text(principal_id.to_owned())],
                    )
                    .await?
            }
            None => {
                connection
                    .query(
                        "SELECT preference_json, source, updated_at
                         FROM notification_preferences ORDER BY principal_id",
                        (),
                    )
                    .await?
            }
        };
        let mut preferences = Vec::new();
        while let Some(row) = rows.next().await? {
            let preference_json: String = row.get(0)?;
            let source: String = row.get(1)?;
            let updated_at: String = row.get(2)?;
            preferences.push(StoredPreference {
                preference: serde_json::from_str(&preference_json)?,
                source: source.parse()?,
                updated_at: parse_timestamp(&updated_at)?,
            });
        }
        Ok(preferences)
    }

    async fn record_event_inner(
        &self,
        event: &ReminderEvent,
        channels: &[String],
    ) -> Result<bool, NotifyError> {
        let event_json = serde_json::to_string(event)?;
        let now = Utc::now().to_rfc3339();
        let connection = self.connection.lock().await;
        let mut rows = connection
            .query(
                "SELECT 1 FROM reminder_events WHERE event_id = ?1",
                [Value::Text(event.event_id.clone())],
            )
            .await?;
        if rows.next().await?.is_some() {
            return Ok(false);
        }
        drop(rows);

        connection.execute("BEGIN", ()).await?;
        let outcome = async {
            connection
                .execute(
                    "INSERT INTO reminder_events
                        (event_id, principal_id, space_id, entry_path, event_json, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    [
                        Value::Text(event.event_id.clone()),
                        Value::Text(event.principal_id.clone()),
                        Value::Text(stored_space(event)),
                        Value::Text(stored_path(event)),
                        Value::Text(event_json),
                        Value::Text(event.created_at.to_rfc3339()),
                    ],
                )
                .await?;
            for channel in channels {
                connection
                    .execute(
                        "INSERT INTO reminder_deliveries
                            (event_id, channel, state, attempts, last_error, updated_at)
                         VALUES (?1, ?2, ?3, 0, NULL, ?4)",
                        [
                            Value::Text(event.event_id.clone()),
                            Value::Text(channel.clone()),
                            Value::Text(DeliveryState::Pending.as_str().to_owned()),
                            Value::Text(now.clone()),
                        ],
                    )
                    .await?;
            }
            Ok::<(), NotifyError>(())
        }
        .await;
        match outcome {
            Ok(()) => {
                connection.execute("COMMIT", ()).await?;
                Ok(true)
            }
            Err(error) => {
                let _ = connection.execute("ROLLBACK", ()).await;
                Err(error)
            }
        }
    }

    async fn pending_deliveries_inner(
        &self,
        max_attempts: u32,
    ) -> Result<Vec<PendingDelivery>, NotifyError> {
        let connection = self.connection.lock().await;
        let mut rows = connection
            .query(
                "SELECT events.event_json, deliveries.channel, deliveries.attempts
                 FROM reminder_deliveries AS deliveries
                 JOIN reminder_events AS events ON events.event_id = deliveries.event_id
                 WHERE deliveries.state IN ('pending', 'failed') AND deliveries.attempts < ?1
                 ORDER BY events.created_at, deliveries.event_id, deliveries.channel",
                [Value::Integer(i64::from(max_attempts))],
            )
            .await?;
        let mut pending = Vec::new();
        while let Some(row) = rows.next().await? {
            let event_json: String = row.get(0)?;
            let channel: String = row.get(1)?;
            let attempts: i64 = row.get(2)?;
            pending.push(PendingDelivery {
                event: serde_json::from_str(&event_json)?,
                channel,
                attempts: u32::try_from(attempts).unwrap_or(u32::MAX),
            });
        }
        Ok(pending)
    }

    async fn list_reminders_inner(
        &self,
        principal_id: &str,
        limit: usize,
    ) -> Result<Vec<ReminderRecord>, NotifyError> {
        let connection = self.connection.lock().await;
        let mut rows = connection
            .query(
                "SELECT event_json FROM reminder_events WHERE principal_id = ?1
                 ORDER BY created_at DESC, event_id LIMIT ?2",
                [
                    Value::Text(principal_id.to_owned()),
                    Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX)),
                ],
            )
            .await?;
        let mut events: Vec<ReminderEvent> = Vec::new();
        while let Some(row) = rows.next().await? {
            let event_json: String = row.get(0)?;
            events.push(serde_json::from_str(&event_json)?);
        }
        drop(rows);

        drop(connection);
        let mut records = Vec::with_capacity(events.len());
        for event in events {
            let deliveries = self.deliveries_of(&event.event_id).await?;
            records.push(ReminderRecord { event, deliveries });
        }
        Ok(records)
    }

    async fn deliveries_of(&self, event_id: &str) -> Result<Vec<DeliveryStatus>, NotifyError> {
        let connection = self.connection.lock().await;
        let mut rows = connection
            .query(
                "SELECT channel, state, attempts, last_error, updated_at
                 FROM reminder_deliveries WHERE event_id = ?1 ORDER BY channel",
                [Value::Text(event_id.to_owned())],
            )
            .await?;
        let mut deliveries = Vec::new();
        while let Some(row) = rows.next().await? {
            let state: String = row.get(1)?;
            let attempts: i64 = row.get(2)?;
            let updated_at: String = row.get(4)?;
            deliveries.push(DeliveryStatus {
                channel: row.get(0)?,
                state: state.parse()?,
                attempts: u32::try_from(attempts).unwrap_or(u32::MAX),
                last_error: row.get(3)?,
                updated_at: parse_timestamp(&updated_at)?,
            });
        }
        Ok(deliveries)
    }

    async fn forget_entry_inner(
        &self,
        space_id: &SpaceId,
        entry_path: &str,
    ) -> Result<u64, NotifyError> {
        let connection = self.connection.lock().await;
        let entry_filter = [
            Value::Text(space_id.as_str().to_owned()),
            Value::Text(entry_path.to_owned()),
        ];
        connection
            .execute(
                "DELETE FROM reminder_deliveries WHERE event_id IN (
                    SELECT event_id FROM reminder_events
                    WHERE space_id = ?1 AND entry_path = ?2
                 )",
                entry_filter.clone(),
            )
            .await?;
        let removed = connection
            .execute(
                "DELETE FROM reminder_events WHERE space_id = ?1 AND entry_path = ?2",
                entry_filter,
            )
            .await?;
        Ok(removed)
    }
}

impl NotifyStorage for TursoNotifyStore {
    fn migrate(&self) -> NotifyFuture<'_, ()> {
        Box::pin(self.migrate_inner())
    }

    fn seed_preference<'a>(
        &'a self,
        preference: &'a NotificationPreference,
    ) -> NotifyFuture<'a, ()> {
        Box::pin(self.write_preference(preference, PreferenceSource::Config))
    }

    fn set_preference<'a>(
        &'a self,
        preference: &'a NotificationPreference,
    ) -> NotifyFuture<'a, ()> {
        Box::pin(self.write_preference(preference, PreferenceSource::User))
    }

    fn get_preference<'a>(
        &'a self,
        principal_id: &'a str,
    ) -> NotifyFuture<'a, Option<StoredPreference>> {
        Box::pin(async move {
            Ok(self
                .query_preferences(Some(principal_id))
                .await?
                .into_iter()
                .next())
        })
    }

    fn list_preferences(&self) -> NotifyFuture<'_, Vec<StoredPreference>> {
        Box::pin(self.query_preferences(None))
    }

    fn record_event<'a>(
        &'a self,
        event: &'a ReminderEvent,
        channels: &'a [String],
    ) -> NotifyFuture<'a, bool> {
        Box::pin(self.record_event_inner(event, channels))
    }

    fn move_reminders<'a>(
        &'a self,
        from: (&'a SpaceId, &'a str),
        to: (&'a SpaceId, &'a str),
    ) -> NotifyFuture<'a, usize> {
        Box::pin(async move {
            let moved = self
                .rekey_events(from.0, Some(from.1), to.0, Some(to.1))
                .await?;
            // Set reminders that link the entry follow it.
            for mut reminder in self.set_reminders_where("1 = 1", Vec::new()).await? {
                if reminder.space_id.as_ref() == Some(from.0)
                    && reminder.entry_path.as_deref() == Some(from.1)
                {
                    reminder.space_id = Some(to.0.clone());
                    reminder.entry_path = Some(to.1.to_owned());
                    self.put_set_reminder(&reminder).await?;
                }
            }
            Ok(moved)
        })
    }

    fn put_set_reminder<'a>(&'a self, reminder: &'a ManualReminder) -> NotifyFuture<'a, ()> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            connection
                .execute(
                    "INSERT INTO set_reminders (
                        reminder_id, principal_id, reminder_json, state, next_fire_at, created_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT(reminder_id) DO UPDATE SET
                        reminder_json = excluded.reminder_json,
                        state = excluded.state,
                        next_fire_at = excluded.next_fire_at",
                    [
                        Value::Text(reminder.reminder_id.clone()),
                        Value::Text(reminder.principal_id.clone()),
                        Value::Text(serde_json::to_string(reminder)?),
                        Value::Text(reminder.state.as_str().to_owned()),
                        reminder
                            .next_fire_at
                            .map_or(Value::Null, |at| Value::Text(sortable_time(at))),
                        Value::Text(sortable_time(reminder.created_at)),
                    ],
                )
                .await?;
            Ok(())
        })
    }

    fn get_set_reminder<'a>(
        &'a self,
        reminder_id: &'a str,
    ) -> NotifyFuture<'a, Option<ManualReminder>> {
        Box::pin(async move {
            Ok(self
                .set_reminders_where(
                    "reminder_id = ?1",
                    vec![Value::Text(reminder_id.to_owned())],
                )
                .await?
                .into_iter()
                .next())
        })
    }

    fn list_set_reminders<'a>(
        &'a self,
        principal_id: &'a str,
        include_inactive: bool,
    ) -> NotifyFuture<'a, Vec<ManualReminder>> {
        Box::pin(async move {
            let filter = if include_inactive {
                "principal_id = ?1"
            } else {
                "principal_id = ?1 AND state = 'active'"
            };
            self.set_reminders_where(filter, vec![Value::Text(principal_id.to_owned())])
                .await
        })
    }

    fn due_set_reminders(&self, now: DateTime<Utc>) -> NotifyFuture<'_, Vec<ManualReminder>> {
        Box::pin(async move {
            self.set_reminders_where(
                "state = 'active' AND next_fire_at IS NOT NULL AND next_fire_at <= ?1",
                vec![Value::Text(sortable_time(now))],
            )
            .await
        })
    }

    fn next_set_reminder_at(&self) -> NotifyFuture<'_, Option<DateTime<Utc>>> {
        Box::pin(async move {
            Ok(self
                .set_reminders_where("state = 'active' AND next_fire_at IS NOT NULL", Vec::new())
                .await?
                .into_iter()
                .filter_map(|reminder| reminder.next_fire_at)
                .min())
        })
    }

    fn get_event<'a>(&'a self, event_id: &'a str) -> NotifyFuture<'a, Option<ReminderRecord>> {
        Box::pin(async move {
            let event = {
                let connection = self.connection.lock().await;
                let mut rows = connection
                    .query(
                        "SELECT event_json FROM reminder_events WHERE event_id = ?1",
                        [Value::Text(event_id.to_owned())],
                    )
                    .await?;
                match rows.next().await? {
                    Some(row) => serde_json::from_str::<ReminderEvent>(&row.get::<String>(0)?)?,
                    None => return Ok(None),
                }
            };
            let deliveries = self.deliveries_of(event_id).await?;
            Ok(Some(ReminderRecord { event, deliveries }))
        })
    }

    fn mark_event_done<'a>(
        &'a self,
        event_id: &'a str,
        at: DateTime<Utc>,
    ) -> NotifyFuture<'a, bool> {
        Box::pin(async move {
            let Some(record) = self.get_event(event_id).await? else {
                return Ok(false);
            };
            let mut event = record.event;
            event.done_at = Some(at);
            let connection = self.connection.lock().await;
            connection
                .execute(
                    "UPDATE reminder_events SET event_json = ?2 WHERE event_id = ?1",
                    [
                        Value::Text(event_id.to_owned()),
                        Value::Text(serde_json::to_string(&event)?),
                    ],
                )
                .await?;
            // Done means no more nudges about it: unsent deliveries go.
            connection
                .execute(
                    "DELETE FROM reminder_deliveries WHERE event_id = ?1 AND state != 'delivered'",
                    [Value::Text(event_id.to_owned())],
                )
                .await?;
            Ok(true)
        })
    }

    fn prune(&self, before: DateTime<Utc>) -> NotifyFuture<'_, usize> {
        Box::pin(async move {
            let cutoff = Value::Text(sortable_time(before));
            let connection = self.connection.lock().await;
            let mut removed = 0;
            for statement in [
                "DELETE FROM reminder_deliveries WHERE event_id IN (
                    SELECT event_id FROM reminder_events WHERE created_at < ?1)",
                "DELETE FROM reminder_events WHERE created_at < ?1",
                "DELETE FROM set_reminders WHERE state != 'active' AND created_at < ?1",
            ] {
                removed += connection.execute(statement, [cutoff.clone()]).await? as usize;
            }
            Ok(removed)
        })
    }

    fn rename_space<'a>(&'a self, old: &'a SpaceId, new: &'a SpaceId) -> NotifyFuture<'a, usize> {
        Box::pin(async move {
            let moved = self.rekey_events(old, None, new, None).await?;
            for stored in self.query_preferences(None).await? {
                let mut preference = stored.preference;
                if preference.spaces.remove(old) {
                    preference.spaces.insert(new.clone());
                    let connection = self.connection.lock().await;
                    connection
                        .execute(
                            "UPDATE notification_preferences SET preference_json = ?2
                             WHERE principal_id = ?1",
                            [
                                Value::Text(preference.principal_id.clone()),
                                Value::Text(serde_json::to_string(&preference)?),
                            ],
                        )
                        .await?;
                }
            }
            Ok(moved)
        })
    }

    fn pending_deliveries(&self, max_attempts: u32) -> NotifyFuture<'_, Vec<PendingDelivery>> {
        Box::pin(self.pending_deliveries_inner(max_attempts))
    }

    fn update_delivery<'a>(
        &'a self,
        event_id: &'a str,
        channel: &'a str,
        state: DeliveryState,
        attempts: u32,
        last_error: Option<&'a str>,
    ) -> NotifyFuture<'a, ()> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            connection
                .execute(
                    "UPDATE reminder_deliveries
                     SET state = ?3, attempts = ?4, last_error = ?5, updated_at = ?6
                     WHERE event_id = ?1 AND channel = ?2",
                    [
                        Value::Text(event_id.to_owned()),
                        Value::Text(channel.to_owned()),
                        Value::Text(state.as_str().to_owned()),
                        Value::Integer(i64::from(attempts)),
                        match last_error {
                            Some(message) => Value::Text(message.to_owned()),
                            None => Value::Null,
                        },
                        Value::Text(Utc::now().to_rfc3339()),
                    ],
                )
                .await?;
            Ok(())
        })
    }

    fn list_reminders<'a>(
        &'a self,
        principal_id: &'a str,
        limit: usize,
    ) -> NotifyFuture<'a, Vec<ReminderRecord>> {
        Box::pin(self.list_reminders_inner(principal_id, limit))
    }

    fn forget_entry<'a>(
        &'a self,
        space_id: &'a SpaceId,
        entry_path: &'a str,
    ) -> NotifyFuture<'a, u64> {
        Box::pin(self.forget_entry_inner(space_id, entry_path))
    }

    fn create_link_code<'a>(&'a self, code: &'a NewLinkCode) -> NotifyFuture<'a, ()> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let now = Utc::now();
            connection
                .execute(
                    "DELETE FROM link_codes WHERE expires_at < ?1 OR used_at IS NOT NULL",
                    [Value::Text((now - chrono::Duration::days(1)).to_rfc3339())],
                )
                .await?;
            connection
                .execute(
                    "INSERT INTO link_codes
                        (code_hash, principal_id, scope_json, created_at, expires_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    [
                        Value::Text(code.code_hash.clone()),
                        Value::Text(code.principal_id.clone()),
                        Value::Text(code.scope_json.clone()),
                        Value::Text(now.to_rfc3339()),
                        Value::Text(code.expires_at.to_rfc3339()),
                    ],
                )
                .await?;
            Ok(())
        })
    }

    fn redeem_link_code<'a>(
        &'a self,
        code_hash: &'a str,
        now: DateTime<Utc>,
    ) -> NotifyFuture<'a, Option<RedeemedLinkCode>> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let mut rows = connection
                .query(
                    "SELECT principal_id, scope_json, expires_at FROM link_codes
                     WHERE code_hash = ?1 AND used_at IS NULL",
                    [Value::Text(code_hash.to_owned())],
                )
                .await?;
            let Some(row) = rows.next().await? else {
                return Ok(None);
            };
            let principal_id: String = row.get(0)?;
            let scope_json: String = row.get(1)?;
            let expires_at: String = row.get(2)?;
            drop(rows);
            if parse_timestamp(&expires_at)? <= now {
                return Ok(None);
            }
            // The conditional update is what makes a code work once.
            let marked = connection
                .execute(
                    "UPDATE link_codes SET used_at = ?2 WHERE code_hash = ?1 AND used_at IS NULL",
                    [
                        Value::Text(code_hash.to_owned()),
                        Value::Text(now.to_rfc3339()),
                    ],
                )
                .await?;
            Ok((marked == 1).then_some(RedeemedLinkCode {
                principal_id,
                scope_json,
            }))
        })
    }
}

async fn execute_sql_script(connection: &Connection, script: &str) -> Result<(), NotifyError> {
    let without_comments: String = script
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");
    for raw_statement in without_comments.split(';') {
        let statement = raw_statement.trim();
        if !statement.is_empty() {
            connection.execute(statement, ()).await?;
        }
    }
    Ok(())
}

fn parse_timestamp(raw: &str) -> Result<DateTime<Utc>, NotifyError> {
    DateTime::parse_from_rfc3339(raw)
        .map(|timestamp| timestamp.with_timezone(&Utc))
        .map_err(|_| NotifyError::CorruptRecord(format!("bad timestamp `{raw}`")))
}

/// The event's space as the `reminder_events` table keeps it (empty when
/// the event is about no entry).
fn stored_space(event: &ReminderEvent) -> String {
    event
        .space_id
        .as_ref()
        .map(|space| space.as_str().to_owned())
        .unwrap_or_default()
}

fn stored_path(event: &ReminderEvent) -> String {
    event.entry_path.clone().unwrap_or_default()
}

/// A UTC time as stored in the notify tables: RFC 3339 with seconds and
/// `Z`, whose text order is time order.
fn sortable_time(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}
