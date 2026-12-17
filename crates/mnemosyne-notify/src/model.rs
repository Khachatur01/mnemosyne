use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;

use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use chrono_tz::Tz;
use mnemosyne_core::ChannelName;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::cron::CronSchedule;
use crate::error::NotifyError;

pub type NotifyFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, NotifyError>> + Send + 'a>>;

/// Longest reminder lead time a preference may ask for.
pub const MAX_LEAD_DAYS: u32 = 365;
const MAX_LEAD_TIMES: usize = 8;
const MAX_CHANNELS: usize = 8;

/// What a reminder is about: a deadline and how it stands on the owner's
/// local date, or a reminder that fired at its time. (`Scheduled` came from
/// entries' `remind` schedules in earlier builds; old records keep it.)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReminderKind {
    Upcoming {
        days_until_due: i64,
    },
    DueToday,
    Overdue {
        days_overdue: i64,
    },
    /// An entry's `remind` schedule fired.
    Scheduled,
    /// A reminder someone set (`POST /v1/reminders`); `reminder_id` names it.
    Manual {
        reminder_id: String,
    },
}

impl ReminderKind {
    pub fn for_dates(due: NaiveDate, today: NaiveDate) -> Self {
        let days_until_due = (due - today).num_days();
        match days_until_due {
            0 => Self::DueToday,
            days if days > 0 => Self::Upcoming {
                days_until_due: days,
            },
            days => Self::Overdue {
                days_overdue: -days,
            },
        }
    }
}

/// A channel-agnostic reminder for the owner.
///
/// `event_id` is derived from what it is about and the slot,
/// so planning the same reminder twice yields the same id and it is
/// delivered once; moving a due date starts a fresh series.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReminderEvent {
    pub event_id: String,
    /// The entry it is about, when the reminder links one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_path: Option<String>,
    /// The deadline reminder a notice is about (a fired reminder names its
    /// own in its kind; earlier builds' commitments had none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_id: Option<String>,
    /// The entry's title, or a set reminder's message.
    pub title: String,
    /// A deadline's due date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<NaiveDate>,
    #[serde(flatten)]
    pub kind: ReminderKind,
    /// Which planned reminder this is: `before-3`, `due`, `overdue-2`, or
    /// the time a schedule or set reminder fired.
    pub slot: String,
    /// The local date the slot was planned for (it may be sent later, after downtime).
    pub scheduled_for: NaiveDate,
    /// When a schedule or set reminder was due to fire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    /// When the owner marked it done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_at: Option<DateTime<Utc>>,
}

impl ReminderEvent {
    /// One-line human summary, for channels that send plain text.
    pub fn message(&self) -> String {
        let place = self
            .entry_path
            .as_ref()
            .map(|path| format!(" [{path}]"))
            .unwrap_or_default();
        let when = match (&self.kind, self.due) {
            (ReminderKind::Manual { .. }, _) => return format!("Reminder: {}{place}", self.title),
            (ReminderKind::Scheduled, _) => return format!("Scheduled: {}{place}", self.title),
            (ReminderKind::Upcoming { days_until_due: 1 }, _) => "Due tomorrow".to_owned(),
            (ReminderKind::Upcoming { days_until_due }, _) => {
                format!("Due in {days_until_due} days")
            }
            (ReminderKind::DueToday, _) => "Due today".to_owned(),
            (ReminderKind::Overdue { days_overdue: 1 }, _) => "Overdue by 1 day".to_owned(),
            (ReminderKind::Overdue { days_overdue }, _) => {
                format!("Overdue by {days_overdue} days")
            }
        };
        let due = self.due.map(|due| format!(" ({due})")).unwrap_or_default();
        format!("{when}{due}: {}{place}", self.title)
    }

    /// The reminder this event came from, if any.
    pub fn reminder_id(&self) -> Option<&str> {
        match &self.kind {
            ReminderKind::Manual { reminder_id } => Some(reminder_id),
            _ => self.deadline_id.as_deref(),
        }
    }

    /// Whether this reminder is about a deadline (it has a due date).
    pub fn is_deadline(&self) -> bool {
        matches!(
            self.kind,
            ReminderKind::Upcoming { .. } | ReminderKind::DueToday | ReminderKind::Overdue { .. }
        )
    }
}

/// When a reminder fires: once, on a cron schedule in a time zone, or as a
/// deadline: notices at the owner's lead days, on the day, and while
/// overdue, until it is marked done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "repeat", rename_all = "snake_case")]
pub enum ReminderSchedule {
    Once { at: DateTime<Utc> },
    Cron { cron: CronSchedule, timezone: Tz },
    Deadline { due: NaiveDate },
}

impl ReminderSchedule {
    /// The next firing after `after`; `None` when there is none.
    pub fn next_after(&self, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
        match self {
            Self::Once { at } => (*at > after).then_some(*at),
            Self::Cron { cron, timezone } => cron.next_after(after, *timezone),
            // A deadline's notices follow the owner's preference, planned
            // on each pass; it has no firing of its own.
            Self::Deadline { .. } => None,
        }
    }
}

/// Where a set reminder stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManualReminderState {
    /// Waiting for its next firing.
    Active,
    /// Fired for the last time, or (a deadline) marked done.
    Finished,
    Cancelled,
}

impl ManualReminderState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Finished => "finished",
            Self::Cancelled => "cancelled",
        }
    }
}

/// A reminder the owner (or an agent for them) set. It is a nudge, not
/// knowledge: it lives in the reminder store, not in the vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualReminder {
    pub reminder_id: String,
    pub message: String,
    /// An entry it is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_path: Option<String>,
    pub schedule: ReminderSchedule,
    /// Channels to deliver on; empty means the owner's reminder channels.
    #[serde(default)]
    pub channels: BTreeSet<ChannelName>,
    pub state: ManualReminderState,
    /// The next firing while active.
    pub next_fire_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

/// An open deadline the planner may remind about: an active reminder with
/// a due date.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deadline {
    pub reminder_id: String,
    pub entry_path: Option<String>,
    pub title: String,
    pub due: NaiveDate,
}

impl Deadline {
    /// The deadline a reminder sets, if it is an active one.
    pub fn of(reminder: &ManualReminder) -> Option<Self> {
        match reminder.schedule {
            ReminderSchedule::Deadline { due } if reminder.state == ManualReminderState::Active => {
                Some(Self {
                    reminder_id: reminder.reminder_id.clone(),
                    entry_path: reminder.entry_path.clone(),
                    title: reminder.message.clone(),
                    due,
                })
            }
            _ => None,
        }
    }
}

/// Local time of day, written `HH:MM`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct DeliveryTime(pub NaiveTime);

impl Default for DeliveryTime {
    fn default() -> Self {
        Self(NaiveTime::from_hms_opt(9, 0, 0).expect("valid time"))
    }
}

impl fmt::Display for DeliveryTime {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0.format("%H:%M"))
    }
}

impl FromStr for DeliveryTime {
    type Err = NotifyError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        NaiveTime::parse_from_str(text.trim(), "%H:%M")
            .map(Self)
            .map_err(|_| {
                NotifyError::InvalidPreference(format!("`deliver_at` must be HH:MM, got `{text}`"))
            })
    }
}

impl Serialize for DeliveryTime {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for DeliveryTime {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

fn default_enabled() -> bool {
    true
}

fn default_lead_days() -> LeadDays {
    LeadDays::new([1]).expect("within limits")
}

fn default_overdue_repeat_days() -> u32 {
    7
}

fn default_overdue_horizon_days() -> u32 {
    90
}

fn default_timezone() -> Tz {
    Tz::UTC
}

/// Days before a due date to send reminders: each from 1 to [`MAX_LEAD_DAYS`],
/// at most eight, latest first, no repeats. The due date itself is
/// `remind_on_due_date`, not a lead day of 0.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<u32>", into = "Vec<u32>")]
pub struct LeadDays(Vec<u32>);

impl LeadDays {
    pub fn new(days: impl IntoIterator<Item = u32>) -> Result<Self, NotifyError> {
        let mut days: Vec<u32> = days.into_iter().collect();
        if let Some(bad) = days.iter().find(|day| **day == 0 || **day > MAX_LEAD_DAYS) {
            return Err(NotifyError::InvalidPreference(format!(
                "lead day {bad} is not between 1 and {MAX_LEAD_DAYS}"
            )));
        }
        days.sort_unstable_by(|left, right| right.cmp(left));
        days.dedup();
        if days.len() > MAX_LEAD_TIMES {
            return Err(NotifyError::InvalidPreference(format!(
                "at most {MAX_LEAD_TIMES} lead days"
            )));
        }
        Ok(Self(days))
    }

    pub fn days(&self) -> &[u32] {
        &self.0
    }
}

impl TryFrom<Vec<u32>> for LeadDays {
    type Error = NotifyError;

    fn try_from(days: Vec<u32>) -> Result<Self, Self::Error> {
        Self::new(days)
    }
}

impl From<LeadDays> for Vec<u32> {
    fn from(lead_days: LeadDays) -> Self {
        lead_days.0
    }
}

/// When and where the owner wants commitment reminders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotificationPreference {
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Delivery channel names from `[notify.channels]`. With none, reminders
    /// are still recorded and listed by `GET /v1/reminders`.
    #[serde(default)]
    pub channels: BTreeSet<ChannelName>,
    /// Remind this many days before the due date.
    #[serde(default = "default_lead_days")]
    pub lead_days: LeadDays,
    #[serde(default = "default_enabled")]
    pub remind_on_due_date: bool,
    /// Repeat overdue reminders this often; `0` sends a single one.
    #[serde(default = "default_overdue_repeat_days")]
    pub overdue_repeat_days: u32,
    /// Stop overdue reminders this many days after the due date.
    #[serde(default = "default_overdue_horizon_days")]
    pub overdue_horizon_days: u32,
    #[serde(default)]
    pub deliver_at: DeliveryTime,
    #[serde(default = "default_timezone")]
    pub timezone: Tz,
}

impl Default for NotificationPreference {
    fn default() -> Self {
        Self {
            enabled: true,
            channels: BTreeSet::new(),
            lead_days: default_lead_days(),
            remind_on_due_date: true,
            overdue_repeat_days: default_overdue_repeat_days(),
            overdue_horizon_days: default_overdue_horizon_days(),
            deliver_at: DeliveryTime::default(),
            timezone: default_timezone(),
        }
    }
}

impl NotificationPreference {
    /// Checks limits and puts lead days and channels in canonical order.
    pub fn normalize(self) -> Result<Self, NotifyError> {
        if self.channels.len() > MAX_CHANNELS {
            return Err(NotifyError::InvalidPreference(format!(
                "at most {MAX_CHANNELS} channels"
            )));
        }
        Ok(self)
    }
}

/// Where the stored preference came from: config seeds it, the owner's own wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreferenceSource {
    Config,
    User,
}

impl PreferenceSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Config => "config",
            Self::User => "user",
        }
    }
}

impl FromStr for PreferenceSource {
    type Err = NotifyError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "config" => Ok(Self::Config),
            "user" => Ok(Self::User),
            other => Err(NotifyError::CorruptRecord(format!(
                "unknown preference source `{other}`"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPreference {
    pub preference: NotificationPreference,
    pub source: PreferenceSource,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    Pending,
    Delivered,
    /// Failed so far; retried on later ticks until attempts run out.
    Failed,
    /// Given up: attempts ran out, or the reminder got too old to be useful.
    Abandoned,
}

impl DeliveryState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Delivered => "delivered",
            Self::Failed => "failed",
            Self::Abandoned => "abandoned",
        }
    }
}

impl FromStr for DeliveryState {
    type Err = NotifyError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "pending" => Ok(Self::Pending),
            "delivered" => Ok(Self::Delivered),
            "failed" => Ok(Self::Failed),
            "abandoned" => Ok(Self::Abandoned),
            other => Err(NotifyError::CorruptRecord(format!(
                "unknown delivery state `{other}`"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryStatus {
    pub channel: String,
    pub state: DeliveryState,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub updated_at: DateTime<Utc>,
}

/// A recorded reminder with how each of its channels fared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReminderRecord {
    #[serde(flatten)]
    pub event: ReminderEvent,
    pub deliveries: Vec<DeliveryStatus>,
}

/// A delivery still owed: the event and the channel to try.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDelivery {
    pub event: ReminderEvent,
    pub channel: String,
    pub attempts: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preference_parses_from_config_with_defaults_and_normalizes() {
        let preference: NotificationPreference = toml::from_str(
            r#"
            channels = ["phone", "log", "phone"]
            lead_days = [1, 7, 1, 3]
            deliver_at = "08:30"
            timezone = "Asia/Yerevan"
            "#,
        )
        .expect("valid preference");
        let preference = preference.normalize().expect("within limits");
        let channels: Vec<&str> = preference
            .channels
            .iter()
            .map(ChannelName::as_str)
            .collect();
        assert_eq!(channels, ["log", "phone"]);
        assert_eq!(preference.lead_days.days(), [7, 3, 1]);
        assert_eq!(preference.deliver_at.to_string(), "08:30");
        assert_eq!(preference.timezone, chrono_tz::Asia::Yerevan);
        assert!(preference.remind_on_due_date);
        assert_eq!(preference.overdue_repeat_days, 7);

        let json = serde_json::to_value(&preference).unwrap();
        assert_eq!(json["deliver_at"], "08:30");
        assert_eq!(json["timezone"], "Asia/Yerevan");
    }

    #[test]
    fn preference_rejects_bad_values() {
        assert!(LeadDays::new([400]).is_err());
        assert!(
            LeadDays::new([0]).is_err(),
            "the due date has its own switch"
        );
        assert!(LeadDays::new(1..=9).is_err());
        assert!(toml::from_str::<NotificationPreference>("channels = [\" log \"]").is_err());
        assert!(
            toml::from_str::<NotificationPreference>("principal = \"a\"").is_err(),
            "there is one owner"
        );
        assert!(toml::from_str::<NotificationPreference>("deliver_at = \"9am\"").is_err());
        assert!(toml::from_str::<NotificationPreference>("timezone = \"Mars/Base\"").is_err());
        assert!(toml::from_str::<NotificationPreference>("lead_day = [1]").is_err());
    }

    #[test]
    fn reminder_kind_and_message_follow_the_local_date() {
        let due = NaiveDate::from_ymd_opt(2027, 1, 10).unwrap();
        let kind_on =
            |day| ReminderKind::for_dates(due, NaiveDate::from_ymd_opt(2027, 1, day).unwrap());
        assert_eq!(kind_on(7), ReminderKind::Upcoming { days_until_due: 3 });
        assert_eq!(kind_on(10), ReminderKind::DueToday);
        assert_eq!(kind_on(12), ReminderKind::Overdue { days_overdue: 2 });

        let event = ReminderEvent {
            event_id: "id".to_owned(),
            entry_path: Some("commitments/taxes.md".to_owned()),
            deadline_id: None,
            title: "File taxes".to_owned(),
            due: Some(due),
            kind: ReminderKind::Upcoming { days_until_due: 1 },
            slot: "before-1".to_owned(),
            scheduled_for: due.pred_opt().unwrap(),
            fires_at: None,
            created_at: Utc::now(),
            done_at: None,
        };
        assert_eq!(
            event.message(),
            "Due tomorrow (2027-01-10): File taxes [commitments/taxes.md]"
        );
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["kind"], "upcoming");
        assert_eq!(json["days_until_due"], 1);
        assert!(json.get("fires_at").is_none(), "empty fields stay out");
        let round_trip: ReminderEvent = serde_json::from_value(json).unwrap();
        assert_eq!(round_trip, event);

        // A set reminder about no entry.
        let mut set = event.clone();
        set.entry_path = None;
        set.due = None;
        set.title = "Check the oven".to_owned();
        set.kind = ReminderKind::Manual {
            reminder_id: "r1".to_owned(),
        };
        assert_eq!(set.message(), "Reminder: Check the oven");
        assert!(!set.is_deadline());
        let json = serde_json::to_value(&set).unwrap();
        assert_eq!(json["kind"], "manual");
        assert_eq!(json["reminder_id"], "r1");
    }
}
