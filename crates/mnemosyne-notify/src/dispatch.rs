use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::channel::{ChannelConfig, DeliveryChannel};
use crate::error::NotifyError;
use crate::model::{DeliveryState, NotificationPreference};
use crate::store::NotifyStorage;

fn default_tick_seconds() -> u64 {
    300
}

fn default_max_attempts() -> u32 {
    5
}

fn default_max_delivery_age_hours() -> u32 {
    24
}

/// `[notify]`: the reminder scheduler, its channels, and the owner's preference
/// seeded from config (the owner's own setting, made through the API, wins).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotifyConfig {
    /// Turso file for preferences, reminder events and deliveries. Without
    /// it the scheduler does not run.
    #[serde(default)]
    pub db_path: Option<PathBuf>,
    #[serde(default = "default_tick_seconds")]
    pub tick_seconds: u64,
    /// Attempts per channel before a delivery is abandoned.
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,
    /// A reminder not delivered within this many hours is abandoned.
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
            db_path: None,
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryReport {
    pub delivered: usize,
    pub failed: usize,
    pub abandoned: usize,
}

/// Tries every owed delivery once. Failures count an attempt and are retried
/// on the next call; deliveries that run out of attempts, name a channel that
/// is no longer configured, or are too old to be useful are abandoned.
pub async fn deliver_pending(
    store: &dyn NotifyStorage,
    channels: &BTreeMap<String, Arc<dyn DeliveryChannel>>,
    settings: DeliverySettings,
    now: DateTime<Utc>,
) -> Result<DeliveryReport, NotifyError> {
    let max_age = Duration::hours(i64::from(settings.max_delivery_age_hours));
    let mut report = DeliveryReport::default();
    for pending in store.pending_deliveries(settings.max_attempts).await? {
        let event = &pending.event;
        let attempts = pending.attempts + 1;
        let outcome = if now - event.created_at > max_age {
            Err((
                DeliveryState::Abandoned,
                "reminder is too old to deliver".to_owned(),
            ))
        } else {
            match channels.get(&pending.channel) {
                None => Err((
                    DeliveryState::Abandoned,
                    format!("channel `{}` is not configured", pending.channel),
                )),
                Some(channel) => channel.deliver(event).await.map_err(|error| {
                    let state = if attempts >= settings.max_attempts {
                        DeliveryState::Abandoned
                    } else {
                        DeliveryState::Failed
                    };
                    (state, error.to_string())
                }),
            }
        };
        let (state, last_error) = match outcome {
            Ok(()) => (DeliveryState::Delivered, None),
            Err((state, message)) => (state, Some(message)),
        };
        match state {
            DeliveryState::Delivered => report.delivered += 1,
            DeliveryState::Abandoned => report.abandoned += 1,
            DeliveryState::Failed | DeliveryState::Pending => report.failed += 1,
        }
        store
            .update_delivery(
                &event.event_id,
                &pending.channel,
                state,
                attempts,
                last_error.as_deref(),
            )
            .await?;
    }
    Ok(report)
}
