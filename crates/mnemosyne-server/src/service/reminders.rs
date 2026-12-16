//! Reminders the owner sets, entries' schedules, and what
//! happens to a sent reminder (snooze, done). Commitment reminders are
//! planned in the tick in `service.rs`; all kinds share one event log and
//! one delivery path.

use std::collections::BTreeSet;

use chrono::{DateTime, Duration, LocalResult, TimeZone, Utc};
use chrono_tz::Tz;
use mnemosyne_core::LifecycleStatus;
use mnemosyne_ingest::inbox::keys;
use mnemosyne_notify::{
    CronSchedule, ManualReminder, ManualReminderState, ReminderSchedule, ScheduledEntry,
    next_scheduled,
};

use super::{MnemosyneService, extra_text, extract_date};
use crate::api_types::{
    DEFAULT_PAGE_SIZE, PageQuery, ReminderTime, SetReminderRequest, SetReminderView, SnoozeRequest,
    UpcomingReminder, UpcomingRemindersResponse,
};
use crate::error::ServerError;
use crate::paging::Page;

/// How many set reminders may wait at once.
const MAX_ACTIVE_SET_REMINDERS: usize = 500;
/// How far ahead a reminder may be set.
const MAX_AHEAD_DAYS: i64 = 366;
/// A snooze without a wait comes back after this long.
const DEFAULT_SNOOZE_MINUTES: i64 = 10;

impl MnemosyneService {
    /// The time zone the owner's reminders are read in.
    async fn reminder_timezone(&self) -> Result<Tz, ServerError> {
        Ok(match &self.notify_store {
            Some(store) => store
                .get_preference()
                .await?
                .map_or(Tz::UTC, |stored| stored.preference.timezone),
            None => Tz::UTC,
        })
    }

    pub async fn set_reminder(
        &self,
        raw_token: Option<&str>,
        request: SetReminderRequest,
    ) -> Result<SetReminderView, ServerError> {
        self.authenticate(raw_token)?;
        let store = self.notify_runtime()?.store;
        let now = Utc::now();
        if store.list_set_reminders(false).await?.len() >= MAX_ACTIVE_SET_REMINDERS {
            return Err(ServerError::Conflict(format!(
                "at most {MAX_ACTIVE_SET_REMINDERS} reminders may wait at once; cancel some first"
            )));
        }
        let owner_timezone = self.reminder_timezone().await?;
        let schedule = match request.time {
            ReminderTime::In(wait) => ReminderSchedule::Once {
                at: now + wait.duration(),
            },
            ReminderTime::At {
                at,
                offset,
                timezone,
            } => {
                let exact = match offset {
                    Some(offset) => at
                        .and_local_timezone(offset)
                        .single()
                        .map(|time| time.with_timezone(&Utc)),
                    None => {
                        let timezone = timezone.unwrap_or(owner_timezone);
                        match timezone.from_local_datetime(&at) {
                            LocalResult::Single(time) => Some(time.with_timezone(&Utc)),
                            LocalResult::Ambiguous(earliest, _) => {
                                Some(earliest.with_timezone(&Utc))
                            }
                            LocalResult::None => None,
                        }
                    }
                }
                .ok_or_else(|| {
                    ServerError::BadRequest(format!("{at} does not exist in that time zone"))
                })?;
                if exact <= now {
                    return Err(ServerError::BadRequest(format!(
                        "{exact} has passed; give a time to come"
                    )));
                }
                if exact > now + Duration::days(MAX_AHEAD_DAYS) {
                    return Err(ServerError::BadRequest(
                        "a reminder is at most a year away".to_owned(),
                    ));
                }
                ReminderSchedule::Once { at: exact }
            }
            ReminderTime::Cron { cron, timezone } => ReminderSchedule::Cron {
                cron,
                timezone: timezone.unwrap_or(owner_timezone),
            },
        };
        let next_fire_at = schedule
            .next_after(now)
            .ok_or_else(|| ServerError::BadRequest("that schedule never fires".to_owned()))?;
        let entry_path = match request.link {
            Some(link) => Some(self.resolve_reminder_link(&link)?),
            None => None,
        };
        self.require_known_channels(&request.channels)?;
        let reminder = ManualReminder {
            reminder_id: new_reminder_id()?,
            message: request.message.to_string(),
            entry_path,
            schedule,
            channels: request.channels,
            state: ManualReminderState::Active,
            next_fire_at: Some(next_fire_at),
            created_at: now,
        };
        store.put_set_reminder(&reminder).await?;
        self.reminder_changes.notify_one();
        Ok(set_reminder_view(&reminder))
    }

    /// A link a reminder may carry: the path of an entry that exists, with
    /// or without `.md`, or a link to it as written in an entry.
    fn resolve_reminder_link(&self, link: &str) -> Result<String, ServerError> {
        let vault = self.vault();
        let targets = crate::restructure::LinkTargets::of(&vault.list()?);
        let stem = targets
            .resolve(link)
            .ok_or_else(|| ServerError::NotFound(format!("`{link}` names no entry")))?;
        Ok(format!("{stem}.md"))
    }

    fn require_known_channels(
        &self,
        channels: &BTreeSet<mnemosyne_core::ChannelName>,
    ) -> Result<(), ServerError> {
        let runtime = self.runtime();
        for channel in channels {
            if !runtime.channels.contains_key(channel.as_str()) {
                return Err(ServerError::BadRequest(format!(
                    "there is no channel `{channel}`"
                )));
            }
        }
        Ok(())
    }

    /// Set reminders waiting to fire and entries' schedules, soonest first.
    pub async fn upcoming_reminders(
        &self,
        raw_token: Option<&str>,
        query: PageQuery,
    ) -> Result<UpcomingRemindersResponse, ServerError> {
        self.authenticate(raw_token)?;
        let store = self.notify_runtime()?.store;
        let now = Utc::now();
        let mut upcoming = Vec::new();
        for reminder in store.list_set_reminders(false).await? {
            let Some(next_fire_at) = reminder.next_fire_at else {
                continue;
            };
            upcoming.push(UpcomingReminder {
                source: "set".to_owned(),
                reminder_id: Some(reminder.reminder_id.clone()),
                title: reminder.message.clone(),
                link: reminder.entry_path.clone(),
                repeat: repeat_text(&reminder.schedule),
                next_fire_at,
            });
        }
        let timezone = self.reminder_timezone().await?;
        for entry in self.scheduled_entries()? {
            if let Some(next_fire_at) = next_scheduled(&entry, timezone, now) {
                upcoming.push(UpcomingReminder {
                    source: "schedule".to_owned(),
                    reminder_id: None,
                    title: entry.title.clone(),
                    link: Some(entry.entry_path.clone()),
                    repeat: entry.schedule.to_string(),
                    next_fire_at,
                });
            }
        }
        upcoming.sort_by_key(|reminder| reminder.next_fire_at);
        let (reminders, page) =
            Page::new(query.offset, query.limit, DEFAULT_PAGE_SIZE).cut(upcoming);
        Ok(UpcomingRemindersResponse { reminders, page })
    }

    pub async fn cancel_reminder(
        &self,
        raw_token: Option<&str>,
        reminder_id: &str,
    ) -> Result<SetReminderView, ServerError> {
        self.authenticate(raw_token)?;
        let store = self.notify_runtime()?.store;
        let mut reminder = store
            .get_set_reminder(reminder_id)
            .await?
            .ok_or_else(|| ServerError::NotFound(format!("no reminder `{reminder_id}`")))?;
        reminder.state = ManualReminderState::Cancelled;
        reminder.next_fire_at = None;
        store.put_set_reminder(&reminder).await?;
        self.reminder_changes.notify_one();
        Ok(set_reminder_view(&reminder))
    }

    /// Brings a sent reminder back after a wait, as a new set reminder, and
    /// marks this one done.
    pub async fn snooze_reminder(
        &self,
        raw_token: Option<&str>,
        event_id: &str,
        request: SnoozeRequest,
    ) -> Result<SetReminderView, ServerError> {
        self.authenticate(raw_token)?;
        let store = self.notify_runtime()?.store;
        let record = store
            .get_event(event_id)
            .await?
            .ok_or_else(|| ServerError::NotFound(format!("no reminder `{event_id}`")))?;
        let now = Utc::now();
        let wait = request
            .in_
            .map_or(Duration::minutes(DEFAULT_SNOOZE_MINUTES), |wait| {
                wait.duration()
            });
        let event = record.event;
        let at = now + wait;
        let reminder = ManualReminder {
            reminder_id: new_reminder_id()?,
            message: event.title.clone(),
            entry_path: event.entry_path.clone(),
            schedule: ReminderSchedule::Once { at },
            channels: BTreeSet::new(),
            state: ManualReminderState::Active,
            next_fire_at: Some(at),
            created_at: now,
        };
        store.put_set_reminder(&reminder).await?;
        store.mark_event_done(event_id, now).await?;
        self.reminder_changes.notify_one();
        Ok(set_reminder_view(&reminder))
    }

    /// Marks a sent reminder done: deliveries not yet made are dropped.
    pub async fn reminder_done(
        &self,
        raw_token: Option<&str>,
        event_id: &str,
    ) -> Result<DateTime<Utc>, ServerError> {
        self.authenticate(raw_token)?;
        let store = self.notify_runtime()?.store;
        store
            .get_event(event_id)
            .await?
            .ok_or_else(|| ServerError::NotFound(format!("no reminder `{event_id}`")))?;
        let now = Utc::now();
        store.mark_event_done(event_id, now).await?;
        Ok(now)
    }

    /// Live entries whose type takes schedules and that carry a valid
    /// `remind` schedule.
    pub(crate) fn scheduled_entries(&self) -> Result<Vec<ScheduledEntry>, ServerError> {
        let catalog = self.runtime().catalog.clone();
        let mut entries = Vec::new();
        for (path, document) in self.vault().read_all_entries()? {
            let frontmatter = &document.frontmatter;
            if !catalog.has_schedules(&frontmatter.entry_type) {
                continue;
            }
            let status = frontmatter
                .status
                .as_deref()
                .unwrap_or(LifecycleStatus::Active.as_str());
            if status == LifecycleStatus::Inbox.as_str()
                || status == LifecycleStatus::Archived.as_str()
            {
                continue;
            }
            let Some(schedule) = extra_text(&frontmatter.extra, keys::REMIND)
                .and_then(|text| text.parse::<CronSchedule>().ok())
            else {
                continue;
            };
            entries.push(ScheduledEntry {
                entry_path: path.to_string(),
                title: frontmatter
                    .title
                    .clone()
                    .unwrap_or_else(|| path.to_string()),
                schedule,
                until: extract_date(frontmatter, keys::REMIND_UNTIL),
            });
        }
        Ok(entries)
    }
}

pub(crate) fn set_reminder_view(reminder: &ManualReminder) -> SetReminderView {
    SetReminderView {
        reminder_id: reminder.reminder_id.clone(),
        message: reminder.message.clone(),
        link: reminder.entry_path.clone(),
        repeat: repeat_text(&reminder.schedule),
        timezone: match &reminder.schedule {
            ReminderSchedule::Cron { timezone, .. } => Some(timezone.to_string()),
            ReminderSchedule::Once { .. } => None,
        },
        next_fire_at: reminder.next_fire_at,
        state: reminder.state.as_str().to_owned(),
        channels: reminder.channels.iter().map(ToString::to_string).collect(),
    }
}

fn repeat_text(schedule: &ReminderSchedule) -> String {
    match schedule {
        ReminderSchedule::Once { .. } => "once".to_owned(),
        ReminderSchedule::Cron { cron, .. } => cron.to_string(),
    }
}

/// A short random id for a set reminder.
fn new_reminder_id() -> Result<String, ServerError> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes)
        .map_err(|error| ServerError::Config(format!("no randomness: {error}")))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}
