//! Reminders people set for themselves, entries' schedules, and what
//! happens to a sent reminder (snooze, done). Commitment reminders are
//! planned in the tick in `service.rs`; all kinds share one event log and
//! one delivery path.

use std::collections::BTreeSet;

use chrono::{DateTime, Duration, LocalResult, TimeZone, Utc};
use chrono_tz::Tz;
use mnemosyne_core::{LifecycleStatus, SpaceId, resolve_link_target};
use mnemosyne_ingest::inbox::keys;
use mnemosyne_notify::{
    CronSchedule, ManualReminder, ManualReminderState, ReminderSchedule, ScheduledEntry,
    next_scheduled,
};
use mnemosyne_policy::{AuthenticatedToken, Operation, Principal, PrincipalKind};
use mnemosyne_store::EntryPath;

use super::{MnemosyneService, extra_text, extract_date};
use crate::api_types::{
    DEFAULT_PAGE_SIZE, PageQuery, ReminderTime, SetReminderRequest, SetReminderView, SnoozeRequest,
    UpcomingReminder, UpcomingRemindersResponse,
};
use crate::error::ServerError;
use crate::paging::Page;

/// How many set reminders one person may have waiting.
const MAX_ACTIVE_SET_REMINDERS: usize = 500;
/// How far ahead a reminder may be set.
const MAX_AHEAD_DAYS: i64 = 366;
/// A snooze without a wait comes back after this long.
const DEFAULT_SNOOZE_MINUTES: i64 = 10;

/// Who reminders are for, and who asked.
pub(crate) struct ReminderOwner {
    pub(crate) caller: AuthenticatedToken,
    pub(crate) owner: Principal,
}

impl MnemosyneService {
    /// A user manages their own reminders; an agent those of the user it
    /// works for. Either needs `manage_notifications` on its token.
    pub(crate) async fn reminder_owner(
        &self,
        raw_token: Option<&str>,
    ) -> Result<ReminderOwner, ServerError> {
        let caller = self
            .policy
            .authenticate(raw_token, Operation::ManageNotifications, None, None)
            .await?;
        if caller.principal.kind == PrincipalKind::User {
            self.policy
                .authorize_personal(&caller, Operation::ManageNotifications, None)
                .await?;
            let owner = caller.principal.clone();
            return Ok(ReminderOwner { caller, owner });
        }
        let refused = || {
            ServerError::Forbidden(
                "this agent works for nobody, so it has no reminders to manage".to_owned(),
            )
        };
        if !caller
            .allowed_operations
            .contains(&Operation::ManageNotifications)
        {
            return Err(ServerError::Forbidden(
                "the token does not allow `manage_notifications`".to_owned(),
            ));
        }
        let owner_id = self
            .policy
            .acts_for(&caller.principal.principal_id)
            .await?
            .ok_or_else(refused)?;
        let owner = self
            .policy
            .get_principal(&owner_id)
            .await?
            .filter(|owner| owner.kind == PrincipalKind::User)
            .ok_or_else(refused)?;
        Ok(ReminderOwner { caller, owner })
    }

    /// The time zone reminders for `principal_id` are read in.
    async fn reminder_timezone(&self, principal_id: &str) -> Result<Tz, ServerError> {
        Ok(match &self.notify_store {
            Some(store) => store
                .get_preference(principal_id)
                .await?
                .map_or(Tz::UTC, |stored| stored.preference.timezone),
            None => Tz::UTC,
        })
    }

    /// Whether `principal_id` may read `space_id` by membership.
    pub(crate) async fn member_may_read(
        &self,
        space_id: &SpaceId,
        principal_id: &str,
    ) -> Result<bool, ServerError> {
        let Some(role) = self.policy.get_membership(space_id, principal_id).await? else {
            return Ok(false);
        };
        Ok(self
            .policy
            .get_role(&role)
            .await?
            .is_some_and(|definition| definition.allows(Operation::Read)))
    }

    pub async fn set_reminder(
        &self,
        raw_token: Option<&str>,
        request: SetReminderRequest,
    ) -> Result<SetReminderView, ServerError> {
        let ReminderOwner { caller, owner } = self.reminder_owner(raw_token).await?;
        let store = self.notify_runtime()?.store;
        let now = Utc::now();
        if store
            .list_set_reminders(&owner.principal_id, false)
            .await?
            .len()
            >= MAX_ACTIVE_SET_REMINDERS
        {
            return Err(ServerError::Conflict(format!(
                "at most {MAX_ACTIVE_SET_REMINDERS} reminders may wait at once; cancel some first"
            )));
        }
        let owner_timezone = self.reminder_timezone(&owner.principal_id).await?;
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
        let (space_id, entry_path) = match request.link {
            Some(link) => {
                let (space, path) = self.resolve_reminder_link(&link, &owner).await?;
                (Some(space), Some(path))
            }
            None => (None, None),
        };
        self.require_known_channels(&request.channels)?;
        let reminder = ManualReminder {
            reminder_id: new_reminder_id()?,
            principal_id: owner.principal_id.clone(),
            created_by: caller.principal.principal_id.clone(),
            message: request.message.to_string(),
            space_id,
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

    /// A link a reminder may carry: `space/path`, in a space its owner reads,
    /// to an entry that exists.
    async fn resolve_reminder_link(
        &self,
        link: &str,
        owner: &Principal,
    ) -> Result<(SpaceId, String), ServerError> {
        let space_ids = self.runtime().space_ids.clone();
        let fallback = space_ids
            .first()
            .cloned()
            .ok_or_else(|| ServerError::BadRequest("there are no spaces to link".to_owned()))?;
        let target = resolve_link_target(link, &fallback, |candidate| {
            space_ids.iter().any(|known| known.as_str() == candidate)
        });
        if !target.explicit {
            return Err(ServerError::BadRequest(format!(
                "`{link}`: write the link with its space first, such as `home/people/sam`"
            )));
        }
        if !self
            .member_may_read(&target.space, &owner.principal_id)
            .await?
        {
            return Err(ServerError::Forbidden(format!(
                "`{}` cannot read space `{}`",
                owner.principal_id, target.space
            )));
        }
        let path = if target.path.ends_with(".md") {
            target.path.to_owned()
        } else {
            format!("{}.md", target.path)
        };
        let entry_path = EntryPath::new(&path)?;
        self.require_space(&target.space)?.read(&entry_path)?;
        Ok((target.space, path))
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
        let ReminderOwner { owner, .. } = self.reminder_owner(raw_token).await?;
        let store = self.notify_runtime()?.store;
        let now = Utc::now();
        let mut upcoming = Vec::new();
        for reminder in store.list_set_reminders(&owner.principal_id, false).await? {
            let Some(next_fire_at) = reminder.next_fire_at else {
                continue;
            };
            upcoming.push(UpcomingReminder {
                source: "set".to_owned(),
                reminder_id: Some(reminder.reminder_id.clone()),
                title: reminder.message.clone(),
                link: reminder_link(&reminder),
                repeat: repeat_text(&reminder.schedule),
                next_fire_at,
            });
        }
        let timezone = self.reminder_timezone(&owner.principal_id).await?;
        for space_id in self.runtime().space_ids.clone() {
            if !self.member_may_read(&space_id, &owner.principal_id).await? {
                continue;
            }
            for entry in self.scheduled_entries(&space_id)? {
                if !super::assignee_matches(
                    entry.assignee.as_deref(),
                    &owner.principal_id,
                    &owner.display_name,
                ) {
                    continue;
                }
                if let Some(next_fire_at) = next_scheduled(&entry, timezone, now) {
                    upcoming.push(UpcomingReminder {
                        source: "schedule".to_owned(),
                        reminder_id: None,
                        title: entry.title.clone(),
                        link: Some(format!("{}/{}", entry.space_id, entry.entry_path)),
                        repeat: entry.schedule.to_string(),
                        next_fire_at,
                    });
                }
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
        let ReminderOwner { owner, .. } = self.reminder_owner(raw_token).await?;
        let store = self.notify_runtime()?.store;
        let mut reminder = store
            .get_set_reminder(reminder_id)
            .await?
            .filter(|reminder| reminder.principal_id == owner.principal_id)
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
        let ReminderOwner { caller, owner } = self.reminder_owner(raw_token).await?;
        let store = self.notify_runtime()?.store;
        let record = store
            .get_event(event_id)
            .await?
            .filter(|record| record.event.principal_id == owner.principal_id)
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
            principal_id: owner.principal_id.clone(),
            created_by: caller.principal.principal_id.clone(),
            message: event.title.clone(),
            space_id: event.space_id.clone(),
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
        let ReminderOwner { owner, .. } = self.reminder_owner(raw_token).await?;
        let store = self.notify_runtime()?.store;
        store
            .get_event(event_id)
            .await?
            .filter(|record| record.event.principal_id == owner.principal_id)
            .ok_or_else(|| ServerError::NotFound(format!("no reminder `{event_id}`")))?;
        let now = Utc::now();
        store.mark_event_done(event_id, now).await?;
        Ok(now)
    }

    /// Live entries of a space whose type takes schedules and that carry a
    /// valid `remind` schedule.
    pub(crate) fn scheduled_entries(
        &self,
        space_id: &SpaceId,
    ) -> Result<Vec<ScheduledEntry>, ServerError> {
        let repository = self.require_space(space_id)?;
        let catalog = self.runtime().catalog.clone();
        let mut entries = Vec::new();
        for (path, document) in repository.read_all_entries()? {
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
                space_id: space_id.clone(),
                entry_path: path.to_string(),
                title: frontmatter
                    .title
                    .clone()
                    .unwrap_or_else(|| path.to_string()),
                schedule,
                until: extract_date(frontmatter, keys::REMIND_UNTIL),
                assignee: extra_text(&frontmatter.extra, keys::ASSIGNEE),
            });
        }
        Ok(entries)
    }
}

pub(crate) fn set_reminder_view(reminder: &ManualReminder) -> SetReminderView {
    SetReminderView {
        reminder_id: reminder.reminder_id.clone(),
        message: reminder.message.clone(),
        link: reminder_link(reminder),
        repeat: repeat_text(&reminder.schedule),
        timezone: match &reminder.schedule {
            ReminderSchedule::Cron { timezone, .. } => Some(timezone.to_string()),
            ReminderSchedule::Once { .. } => None,
        },
        next_fire_at: reminder.next_fire_at,
        state: reminder.state.as_str().to_owned(),
        created_by: reminder.created_by.clone(),
        channels: reminder.channels.iter().map(ToString::to_string).collect(),
    }
}

fn reminder_link(reminder: &ManualReminder) -> Option<String> {
    match (&reminder.space_id, &reminder.entry_path) {
        (Some(space), Some(path)) => Some(format!("{space}/{path}")),
        _ => None,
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
