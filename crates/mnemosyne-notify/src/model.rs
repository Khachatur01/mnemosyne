use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;

use chrono::{DateTime, NaiveTime, Utc};
use chrono_tz::Tz;
use mnemosyne_core::ChannelName;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::channel::ChannelConfig;
use crate::error::NotifyError;

pub type NotifyFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, NotifyError>> + Send + 'a>>;

/// Longest lead time a notification preference may ask for.
pub const MAX_LEAD_DAYS: u32 = 365;
const MAX_LEAD_TIMES: usize = 8;
const MAX_CHANNELS: usize = 8;

fn default_tick_seconds() -> u64 {
    300
}

fn default_max_attempts() -> u32 {
    5
}

fn default_max_delivery_age_hours() -> u32 {
    24
}

/// `[notify]`: the trigger scheduler, its channels, and the owner's preference
/// seeded from config (the owner's own setting, made through the API, wins).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotifyConfig {
    #[serde(default = "default_tick_seconds")]
    pub tick_seconds: u64,
    /// Attempts per channel before a delivery is abandoned.
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,
    /// An attention event not delivered within this many hours is abandoned.
    #[serde(default = "default_max_delivery_age_hours")]
    pub max_delivery_age_hours: u32,
    #[serde(default)]
    pub channels: Vec<ChannelConfig>,
    #[serde(default)]
    pub preference: Option<NotificationPreference>,
}

impl NotifyConfig {
    pub fn delivery_settings(&self) -> DeliverySettings {
        DeliverySettings {
            max_attempts: self.max_attempts.max(1),
            max_delivery_age_hours: self.max_delivery_age_hours,
        }
    }
}

impl Default for NotifyConfig {
    fn default() -> Self {
        Self {
            tick_seconds: default_tick_seconds(),
            max_attempts: default_max_attempts(),
            max_delivery_age_hours: default_max_delivery_age_hours(),
            channels: Vec::new(),
            preference: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeliverySettings {
    pub max_attempts: u32,
    pub max_delivery_age_hours: u32,
}

impl Default for DeliverySettings {
    fn default() -> Self {
        Self {
            max_attempts: default_max_attempts(),
            max_delivery_age_hours: default_max_delivery_age_hours(),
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

/// Days before a due date to send deadline notifications: each from 1 to
/// [`MAX_LEAD_DAYS`], at most eight, latest first, no repeats.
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

/// When and where the owner wants trigger and deadline notifications.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotificationPreference {
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Delivery channel names from `[notify.channels]`. With none, events
    /// are still recorded in `memory.turso` (`GET /v1/attention/events`).
    #[serde(default)]
    pub channels: BTreeSet<ChannelName>,
    /// Default lead days before deadline triggers.
    #[serde(default = "default_lead_days")]
    pub lead_days: LeadDays,
    #[serde(default = "default_enabled")]
    pub remind_on_due_date: bool,
    /// Repeat overdue notices this often; `0` sends a single one.
    #[serde(default = "default_overdue_repeat_days")]
    pub overdue_repeat_days: u32,
    /// Stop overdue notices this many days after the due date.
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
}
