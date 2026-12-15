use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;

use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use chrono_tz::Tz;
use mnemosyne_core::{ChannelName, SpaceId};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::NotifyError;

pub type NotifyFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, NotifyError>> + Send + 'a>>;

/// Longest reminder lead time a preference may ask for.
pub const MAX_LEAD_DAYS: u32 = 365;
const MAX_LEAD_TIMES: usize = 8;
const MAX_CHANNELS: usize = 8;

/// How a commitment stands on the recipient's local date when the reminder is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReminderKind {
    Upcoming { days_until_due: i64 },
    DueToday,
    Overdue { days_overdue: i64 },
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

/// A channel-agnostic reminder for one recipient about one commitment.
///
/// `event_id` is derived from the recipient, the entry, its due date and the
/// reminder slot, so planning the same reminder twice yields the same id and
/// it is delivered once; moving the due date starts a fresh series.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReminderEvent {
    pub event_id: String,
    pub principal_id: String,
    pub space_id: SpaceId,
    pub entry_path: String,
    pub title: String,
    pub due: NaiveDate,
    #[serde(flatten)]
    pub kind: ReminderKind,
    /// Which planned reminder this is: `before-3`, `due`, `overdue-2`, ...
    pub slot: String,
    /// The local date the slot was planned for (it may be sent later, after downtime).
    pub scheduled_for: NaiveDate,
    pub created_at: DateTime<Utc>,
}

impl ReminderEvent {
    /// One-line human summary, for channels that send plain text.
    pub fn message(&self) -> String {
        let when = match self.kind {
            ReminderKind::Upcoming { days_until_due: 1 } => "Due tomorrow".to_owned(),
            ReminderKind::Upcoming { days_until_due } => format!("Due in {days_until_due} days"),
            ReminderKind::DueToday => "Due today".to_owned(),
            ReminderKind::Overdue { days_overdue: 1 } => "Overdue by 1 day".to_owned(),
            ReminderKind::Overdue { days_overdue } => format!("Overdue by {days_overdue} days"),
        };
        format!(
            "{when} ({due}): {title} [{space}:{path}]",
            due = self.due,
            title = self.title,
            space = self.space_id,
            path = self.entry_path
        )
    }
}

/// An open commitment the planner may remind about. The caller passes only
/// commitments that are live (not inbox, archived or completed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitmentDue {
    pub space_id: SpaceId,
    pub entry_path: String,
    pub title: String,
    pub due: NaiveDate,
    /// Principal id or display name the commitment is assigned to, if any.
    pub assignee: Option<String>,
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

/// When and where one user wants commitment reminders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotificationPreference {
    #[serde(alias = "principal")]
    pub principal_id: String,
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
    /// Only remind about these spaces; empty means every space the user can read.
    #[serde(default)]
    pub spaces: BTreeSet<SpaceId>,
}

impl NotificationPreference {
    pub fn new(principal_id: impl Into<String>) -> Self {
        Self {
            principal_id: principal_id.into(),
            enabled: true,
            channels: BTreeSet::new(),
            lead_days: default_lead_days(),
            remind_on_due_date: true,
            overdue_repeat_days: default_overdue_repeat_days(),
            overdue_horizon_days: default_overdue_horizon_days(),
            deliver_at: DeliveryTime::default(),
            timezone: default_timezone(),
            spaces: BTreeSet::new(),
        }
    }

    /// Checks limits and puts lead days and channels in canonical order.
    pub fn normalize(mut self) -> Result<Self, NotifyError> {
        self.principal_id = self.principal_id.trim().to_owned();
        if self.principal_id.is_empty() {
            return Err(NotifyError::InvalidPreference(
                "`principal_id` must not be empty".to_owned(),
            ));
        }
        if self.channels.len() > MAX_CHANNELS {
            return Err(NotifyError::InvalidPreference(format!(
                "at most {MAX_CHANNELS} channels"
            )));
        }
        Ok(self)
    }

    pub fn covers_space(&self, space_id: &SpaceId) -> bool {
        self.spaces.is_empty() || self.spaces.contains(space_id)
    }
}

/// Where a stored preference came from: config seeds it, a user override wins.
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

/// A one-time code that links a chat account to a user, as stored: only the
/// hash of the code is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewLinkCode {
    pub code_hash: String,
    pub principal_id: String,
    /// The access a token minted on redemption may have; opaque here.
    pub scope_json: String,
    pub expires_at: DateTime<Utc>,
}

/// What redeeming a link code yields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedeemedLinkCode {
    pub principal_id: String,
    pub scope_json: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preference_parses_from_config_with_defaults_and_normalizes() {
        let preference: NotificationPreference = toml::from_str(
            r#"
            principal = "alice"
            channels = ["phone", "log", "phone"]
            lead_days = [1, 7, 1, 3]
            deliver_at = "08:30"
            timezone = "Asia/Yerevan"
            "#,
        )
        .expect("valid preference");
        let preference = preference.normalize().expect("within limits");
        assert_eq!(preference.principal_id, "alice");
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
        assert!(preference.covers_space(&SpaceId::new("anything").unwrap()));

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
        assert!(
            toml::from_str::<NotificationPreference>("principal = \"a\"\nchannels = [\" log \"]")
                .is_err()
        );
        assert!(NotificationPreference::new("  ").normalize().is_err());
        assert!(
            toml::from_str::<NotificationPreference>("principal = \"a\"\ndeliver_at = \"9am\"")
                .is_err()
        );
        assert!(
            toml::from_str::<NotificationPreference>("principal = \"a\"\ntimezone = \"Mars/Base\"")
                .is_err()
        );
        assert!(
            toml::from_str::<NotificationPreference>("principal = \"a\"\nlead_day = [1]").is_err()
        );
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
            principal_id: "alice".to_owned(),
            space_id: SpaceId::new("private").unwrap(),
            entry_path: "commitments/taxes.md".to_owned(),
            title: "File taxes".to_owned(),
            due,
            kind: ReminderKind::Upcoming { days_until_due: 1 },
            slot: "before-1".to_owned(),
            scheduled_for: due.pred_opt().unwrap(),
            created_at: Utc::now(),
        };
        assert_eq!(
            event.message(),
            "Due tomorrow (2027-01-10): File taxes [private:commitments/taxes.md]"
        );
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["kind"], "upcoming");
        assert_eq!(json["days_until_due"], 1);
        let round_trip: ReminderEvent = serde_json::from_value(json).unwrap();
        assert_eq!(round_trip, event);
    }
}
