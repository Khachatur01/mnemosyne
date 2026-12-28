//! Unified Trigger & Attention domain model, cron/deadline schedule math,
//! owner notification preferences, and pluggable [`DeliveryChannel`]s.

mod channel;
mod cron;
mod error;
mod model;
mod trigger;

pub use channel::{
    ChannelConfig, ChannelKind, DeliveryChannel, LogChannel, RecordingChannel, WebhookChannel,
    build_channels,
};
pub use cron::{CronError, CronSchedule};
pub use error::NotifyError;
pub use model::{
    DeliverySettings, DeliveryTime, LeadDays, MAX_LEAD_DAYS, NotificationPreference, NotifyConfig,
    NotifyFuture, PreferenceSource, StoredPreference,
};
pub use trigger::{
    AttemptStatus, AttentionEvent, AttentionEventRecord, BriefingReport, BriefingScope,
    DriftWarning, MAX_TRIGGER_LEAD_DAYS_COUNT, NewTrigger, StaleEntrySummary, Trigger,
    TriggerCondition, TriggerDeliveryAttempt, TriggerFilter, compute_data_date_relative_eval_at,
    compute_deadline_slots, compute_initial_next_eval_at, deterministic_attention_event_id,
    latest_ready_deadline_slot, local_to_utc, next_deadline_slot_after, parse_timezone,
};
