//! Reminders: a pure planner that turns deadlines and the owner's
//! preferences into channel-agnostic [`ReminderEvent`]s, a Turso log that
//! makes each event fire once, and pluggable [`DeliveryChannel`]s.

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
    Deadline, DeliveryState, DeliveryStatus, DeliveryTime, LeadDays, MAX_LEAD_DAYS, ManualReminder,
    ManualReminderState, NotificationPreference, NotifyFuture, PendingDelivery, PreferenceSource,
    ReminderEvent, ReminderKind, ReminderRecord, ReminderSchedule, StoredPreference,
};
pub use planner::{
    deadline_event_id, event_id, manual_event, next_delivery_time, plan_reminder,
    reminder_event_id_for,
};
pub use store::{
    NotifyStorage, SQL_0003_REMINDERS, SQL_0007_LINK_CODES, SQL_0008_SET_REMINDERS,
    TursoNotifyStore,
};
