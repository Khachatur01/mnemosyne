//! Commitment reminders: a pure planner that turns open commitments and
//! per-user preferences into channel-agnostic [`ReminderEvent`]s, a Turso log
//! that makes each event fire once, and pluggable [`DeliveryChannel`]s.

mod channel;
mod cron;
mod dispatch;
mod error;
mod model;
mod planner;
mod store;

pub use channel::{
    ChannelConfig, ChannelKind, DeliveryChannel, LogChannel, RecordingChannel, WebhookChannel,
    build_channels,
};
pub use cron::{CronError, CronSchedule};
pub use dispatch::{DeliveryReport, DeliverySettings, NotifyConfig, deliver_pending};
pub use error::NotifyError;
pub use model::{
    CommitmentDue, DeliveryState, DeliveryStatus, DeliveryTime, LeadDays, MAX_LEAD_DAYS,
    ManualReminder, ManualReminderState, NewLinkCode, NotificationPreference, NotifyFuture,
    PendingDelivery, PreferenceSource, RedeemedLinkCode, ReminderEvent, ReminderKind,
    ReminderRecord, ReminderSchedule, ScheduledEntry, StoredPreference,
};
pub use planner::{
    assignee_matches, event_id, manual_event, next_delivery_time, next_scheduled, plan_reminder,
    plan_scheduled, reminder_event_id_for,
};
pub use store::{NotifyStorage, TursoNotifyStore};
