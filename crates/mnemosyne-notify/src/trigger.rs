//! Unified Trigger & Attention domain model, validation, and schedule math.
//! Pure logic — zero DB or network I/O lives here.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Days, Duration, LocalResult, NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use mnemosyne_core::{
    ChannelName, ColumnName, ContextKind, DeliveryMode, EntryId, EntrySlug, LinkedRowRef, RowId,
    TableSlug, ThresholdOp, TriggerConditionKind, TriggerId, TriggerState,
};
use mnemosyne_tables::QuerySpec;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::cron::CronSchedule;
use crate::error::NotifyError;
use crate::model::{MAX_LEAD_DAYS, NotificationPreference};

pub const MAX_TRIGGER_LEAD_DAYS_COUNT: usize = 16;

fn default_timezone_name() -> String {
    "UTC".to_owned()
}

fn default_deliver_at_local() -> NaiveTime {
    NaiveTime::from_hms_opt(9, 0, 0).expect("valid 09:00 time")
}

fn default_cooldown_hours() -> u32 {
    24
}

/// Condition under which a [`Trigger`] fires or surfaces in a briefing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum TriggerCondition {
    Once {
        at: DateTime<Utc>,
    },
    Cron {
        expr: String,
        #[serde(default = "default_timezone_name")]
        timezone: String,
    },
    Deadline {
        due: NaiveDate,
        #[serde(default)]
        lead_days: Vec<u16>,
    },
    DataDateRelative {
        table: TableSlug,
        row_id: RowId,
        date_column: ColumnName,
        offset_days: i32,
        #[serde(default = "default_deliver_at_local")]
        deliver_at_local: NaiveTime,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
    },
    DataThreshold {
        query: QuerySpec,
        operator: ThresholdOp,
        threshold: f64,
        #[serde(default = "default_cooldown_hours")]
        cooldown_hours: u32,
    },
    Drift {
        entity_id: EntryId,
        max_silence_days: u16,
        #[serde(default)]
        check_tables: Vec<TableSlug>,
    },
    Context {
        context_kind: ContextKind,
        entity_id: EntryId,
    },
}

impl TriggerCondition {
    pub fn kind(&self) -> TriggerConditionKind {
        match self {
            Self::Once { .. } => TriggerConditionKind::Once,
            Self::Cron { .. } => TriggerConditionKind::Cron,
            Self::Deadline { .. } => TriggerConditionKind::Deadline,
            Self::DataDateRelative { .. } => TriggerConditionKind::DataDateRelative,
            Self::DataThreshold { .. } => TriggerConditionKind::DataThreshold,
            Self::Drift { .. } => TriggerConditionKind::Drift,
            Self::Context { .. } => TriggerConditionKind::Context,
        }
    }

    pub fn default_delivery_mode(&self) -> DeliveryMode {
        match self {
            Self::Context { .. } => DeliveryMode::PullOnly,
            _ => DeliveryMode::Push,
        }
    }

    pub fn validate(&self, delivery_mode: DeliveryMode) -> Result<(), NotifyError> {
        match self {
            Self::Once { .. } => Ok(()),
            Self::Cron { expr, timezone } => {
                let cron: CronSchedule = expr.parse().map_err(|err: crate::CronError| {
                    NotifyError::InvalidTrigger(format!("invalid cron expression `{expr}`: {err}"))
                })?;
                let tz = parse_timezone(timezone)?;
                if cron.next_after(Utc::now(), tz).is_none() {
                    return Err(NotifyError::InvalidTrigger(format!(
                        "cron schedule `{expr}` never fires in `{timezone}`"
                    )));
                }
                Ok(())
            }
            Self::Deadline { lead_days, .. } => {
                if lead_days.len() > MAX_TRIGGER_LEAD_DAYS_COUNT {
                    return Err(NotifyError::InvalidTrigger(format!(
                        "at most {MAX_TRIGGER_LEAD_DAYS_COUNT} lead_days entries are allowed"
                    )));
                }
                for &day in lead_days {
                    if u32::from(day) > MAX_LEAD_DAYS {
                        return Err(NotifyError::InvalidTrigger(format!(
                            "lead day {day} exceeds maximum {MAX_LEAD_DAYS}"
                        )));
                    }
                }
                Ok(())
            }
            Self::DataDateRelative { timezone, .. } => {
                if let Some(tz_name) = timezone {
                    let _ = parse_timezone(tz_name)?;
                }
                Ok(())
            }
            Self::DataThreshold {
                query, threshold, ..
            } => {
                if !threshold.is_finite() {
                    return Err(NotifyError::InvalidTrigger(
                        "threshold must be a finite number".to_owned(),
                    ));
                }
                if query.select.len() != 1 {
                    return Err(NotifyError::InvalidTrigger(
                        "data_threshold query must select exactly one scalar column or aggregate"
                            .to_owned(),
                    ));
                }
                Ok(())
            }
            Self::Drift {
                max_silence_days, ..
            } => {
                if *max_silence_days == 0 {
                    return Err(NotifyError::InvalidTrigger(
                        "`max_silence_days` must be at least 1".to_owned(),
                    ));
                }
                Ok(())
            }
            Self::Context { .. } => {
                if delivery_mode != DeliveryMode::PullOnly {
                    return Err(NotifyError::InvalidTrigger(
                        "context triggers must use `pull_only` delivery mode".to_owned(),
                    ));
                }
                Ok(())
            }
        }
    }
}

pub fn parse_timezone(raw: &str) -> Result<Tz, NotifyError> {
    Tz::from_str(raw.trim())
        .map_err(|_| NotifyError::InvalidTrigger(format!("unknown IANA timezone `{raw}`")))
}

/// Full unified Trigger record persisted in `memory.turso`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Trigger {
    pub trigger_id: TriggerId,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub condition: TriggerCondition,
    pub delivery_mode: DeliveryMode,
    #[serde(flatten)]
    pub state: TriggerState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_eval_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fired_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_entities: Vec<EntryId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_row: Option<LinkedRowRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_entity_id: Option<EntryId>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub channels: BTreeSet<ChannelName>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Input parameters for creating a [`Trigger`].
#[derive(Debug, Clone, PartialEq)]
pub struct NewTrigger {
    pub title: String,
    pub body: Option<String>,
    pub condition: TriggerCondition,
    pub delivery_mode: Option<DeliveryMode>,
    pub linked_entities: Vec<EntryId>,
    pub linked_row: Option<LinkedRowRef>,
    pub context_entity_id: Option<EntryId>,
    pub channels: BTreeSet<ChannelName>,
}

/// Query filter for listing triggers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TriggerFilter {
    pub state: Option<mnemosyne_core::TriggerStateFilter>,
    pub condition_kind: Option<TriggerConditionKind>,
    pub context_entity_id: Option<EntryId>,
    pub limit: usize,
    pub offset: usize,
}

/// Recorded firing event in `attention_events`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AttentionEvent {
    pub event_id: String,
    pub trigger_id: TriggerId,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub condition_kind: TriggerConditionKind,
    pub delivery_mode: DeliveryMode,
    pub slot: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_entity_id: Option<EntryId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_entities: Vec<EntryId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_row: Option<LinkedRowRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metric_value: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub digest_events: Vec<String>,
    pub fired_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

impl AttentionEvent {
    pub fn message(&self) -> String {
        if let Some(body) = self
            .body
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty())
        {
            format!("{}: {}", self.title, body)
        } else {
            self.title.clone()
        }
    }
}

/// Outcome status recorded in `delivery_attempts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptStatus {
    Sent,
    Failed,
    Abandoned,
}

impl AttemptStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Failed => "failed",
            Self::Abandoned => "abandoned",
        }
    }
}

impl fmt::Display for AttemptStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for AttemptStatus {
    type Err = NotifyError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text.trim() {
            "sent" => Ok(Self::Sent),
            "failed" => Ok(Self::Failed),
            "abandoned" => Ok(Self::Abandoned),
            other => Err(NotifyError::CorruptRecord(format!(
                "unknown delivery attempt status `{other}`"
            ))),
        }
    }
}

/// One row from `delivery_attempts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerDeliveryAttempt {
    pub attempt_id: i64,
    pub event_id: String,
    pub channel_name: String,
    pub status: AttemptStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub attempted_at: DateTime<Utc>,
}

/// Attention event enriched with its delivery attempts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AttentionEventRecord {
    #[serde(flatten)]
    pub event: AttentionEvent,
    pub attempts: Vec<TriggerDeliveryAttempt>,
}

/// Scope for `GET /v1/briefing`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BriefingScope {
    #[default]
    Today,
    Week,
    Context,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DriftWarning {
    pub trigger: Trigger,
    pub entity_id: EntryId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_title: Option<String>,
    pub last_activity_at: DateTime<Utc>,
    pub silence_days: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleEntrySummary {
    pub entry_id: EntryId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<EntrySlug>,
    pub entry_type: String,
    pub title: String,
    pub status: String,
    pub stale_after: NaiveDate,
}

/// Result of `get_briefing`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BriefingReport {
    pub scope: BriefingScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<EntryId>,
    pub today: NaiveDate,
    pub due_triggers: Vec<Trigger>,
    pub context_triggers: Vec<Trigger>,
    pub drift_warnings: Vec<DriftWarning>,
    pub stale_entries: Vec<StaleEntrySummary>,
}

/// Converts a local `(NaiveDate, NaiveTime)` in `tz` to UTC.
pub fn local_to_utc(date: NaiveDate, time: NaiveTime, tz: Tz) -> DateTime<Utc> {
    let local_dt = date.and_time(time);
    match tz.from_local_datetime(&local_dt) {
        LocalResult::Single(dt) => dt.with_timezone(&Utc),
        LocalResult::Ambiguous(earliest, _) => earliest.with_timezone(&Utc),
        LocalResult::None => (local_dt + Duration::hours(1))
            .and_local_timezone(tz)
            .earliest()
            .map_or_else(|| local_dt.and_utc(), |dt| dt.with_timezone(&Utc)),
    }
}

/// Computes `next_eval_at` for a `DataDateRelative` trigger given the row's current date.
pub fn compute_data_date_relative_eval_at(
    base_date: NaiveDate,
    offset_days: i32,
    deliver_at_local: NaiveTime,
    tz: Tz,
) -> Option<DateTime<Utc>> {
    let target_date = base_date.checked_add_signed(Duration::days(i64::from(offset_days)))?;
    Some(local_to_utc(target_date, deliver_at_local, tz))
}

/// Computes ordered `(slot_name, utc_fire_at)` slots for a `Deadline` condition.
pub fn compute_deadline_slots(
    due: NaiveDate,
    lead_days: &[u16],
    pref: &NotificationPreference,
) -> Vec<(String, DateTime<Utc>)> {
    let mut leads: Vec<u16> = lead_days.iter().copied().filter(|&d| d > 0).collect();
    leads.sort_unstable_by(|a, b| b.cmp(a));
    leads.dedup();

    let mut slots: Vec<(String, DateTime<Utc>)> = Vec::new();
    for day in leads {
        if let Some(date) = due.checked_sub_days(Days::new(u64::from(day))) {
            slots.push((
                format!("before-{day}"),
                local_to_utc(date, pref.deliver_at.0, pref.timezone),
            ));
        }
    }
    slots.push((
        "due".to_owned(),
        local_to_utc(due, pref.deliver_at.0, pref.timezone),
    ));

    if pref.overdue_horizon_days > 0
        && let Some(first_overdue) = due.succ_opt()
    {
        if pref.overdue_repeat_days == 0 {
            slots.push((
                "overdue-0".to_owned(),
                local_to_utc(first_overdue, pref.deliver_at.0, pref.timezone),
            ));
        } else {
            let step = i64::from(pref.overdue_repeat_days);
            let horizon = i64::from(pref.overdue_horizon_days);
            let mut idx = 0i64;
            loop {
                let offset = 1 + idx * step;
                if offset > horizon {
                    break;
                }
                if let Some(date) = due.checked_add_days(Days::new(offset as u64)) {
                    slots.push((
                        format!("overdue-{idx}"),
                        local_to_utc(date, pref.deliver_at.0, pref.timezone),
                    ));
                }
                idx += 1;
            }
        }
    }

    slots
}

/// Latest deadline slot whose scheduled timestamp is `<= now`.
pub fn latest_ready_deadline_slot(
    due: NaiveDate,
    lead_days: &[u16],
    pref: &NotificationPreference,
    now: DateTime<Utc>,
) -> Option<(String, DateTime<Utc>)> {
    compute_deadline_slots(due, lead_days, pref)
        .into_iter()
        .filter(|(_, ts)| *ts <= now)
        .max_by_key(|(_, ts)| *ts)
}

/// Earliest deadline slot whose scheduled timestamp is strictly `> after`.
pub fn next_deadline_slot_after(
    due: NaiveDate,
    lead_days: &[u16],
    pref: &NotificationPreference,
    after: DateTime<Utc>,
) -> Option<(String, DateTime<Utc>)> {
    compute_deadline_slots(due, lead_days, pref)
        .into_iter()
        .find(|(_, ts)| *ts > after)
}

/// Computes the initial `next_eval_at` when creating a trigger.
pub fn compute_initial_next_eval_at(
    condition: &TriggerCondition,
    now: DateTime<Utc>,
    pref: &NotificationPreference,
    row_date: Option<NaiveDate>,
) -> Result<Option<DateTime<Utc>>, NotifyError> {
    match condition {
        TriggerCondition::Once { at } => Ok(Some(*at)),
        TriggerCondition::Cron { expr, timezone } => {
            let cron: CronSchedule = expr.parse().map_err(|err: crate::CronError| {
                NotifyError::InvalidTrigger(format!("invalid cron `{expr}`: {err}"))
            })?;
            let tz = parse_timezone(timezone)?;
            Ok(cron.next_after(now, tz))
        }
        TriggerCondition::Deadline { due, lead_days } => {
            let slots = compute_deadline_slots(*due, lead_days, pref);
            // If an upcoming/due/overdue slot is already <= now, evaluate immediately on next tick;
            // otherwise wait for the earliest future slot.
            let next = if slots.iter().any(|(_, ts)| *ts <= now) {
                Some(now)
            } else {
                slots.first().map(|(_, ts)| *ts)
            };
            Ok(next)
        }
        TriggerCondition::DataDateRelative {
            offset_days,
            deliver_at_local,
            timezone,
            ..
        } => {
            let Some(base_date) = row_date else {
                return Ok(None);
            };
            let tz = match timezone.as_deref() {
                Some(raw) => parse_timezone(raw)?,
                None => pref.timezone,
            };
            Ok(compute_data_date_relative_eval_at(
                base_date,
                *offset_days,
                *deliver_at_local,
                tz,
            ))
        }
        TriggerCondition::DataThreshold { .. } | TriggerCondition::Drift { .. } => Ok(Some(now)),
        TriggerCondition::Context { .. } => Ok(None),
    }
}

/// Deterministic `att_<32-hex>` event id derived from `(trigger_id, slot)`.
pub fn deterministic_attention_event_id(trigger_id: &TriggerId, slot: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(trigger_id.as_str().as_bytes());
    hasher.update([0u8]);
    hasher.update(slot.as_bytes());
    let digest = hasher.finalize();
    let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("att_{hex}")
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use mnemosyne_core::EntryId;
    use mnemosyne_tables::{ColumnName, ColumnOrSystem, ColumnRef, QuerySpec, SelectExpr};

    use super::*;

    #[test]
    fn context_trigger_enforces_pull_only_delivery_mode() {
        let entity_id = EntryId::from_parts(1_735_000_000_000, [0x11; 10]);
        let cond = TriggerCondition::Context {
            context_kind: ContextKind::Person,
            entity_id,
        };
        assert!(cond.validate(DeliveryMode::PullOnly).is_ok());
        assert!(cond.validate(DeliveryMode::Push).is_err());
        assert!(cond.validate(DeliveryMode::Digest).is_err());
    }

    #[test]
    fn data_date_relative_computes_exact_offset_and_timezone() {
        let start_date = NaiveDate::from_ymd_opt(2027, 3, 10).unwrap();
        let deliver_at = NaiveTime::from_hms_opt(9, 0, 0).unwrap();
        let utc_ts =
            compute_data_date_relative_eval_at(start_date, -2, deliver_at, Tz::UTC).unwrap();
        assert_eq!(utc_ts, Utc.with_ymd_and_hms(2027, 3, 8, 9, 0, 0).unwrap());

        let yerevan: Tz = "Asia/Yerevan".parse().unwrap();
        let yerevan_ts =
            compute_data_date_relative_eval_at(start_date, -2, deliver_at, yerevan).unwrap();
        assert_eq!(
            yerevan_ts,
            Utc.with_ymd_and_hms(2027, 3, 8, 5, 0, 0).unwrap()
        );
    }

    #[test]
    fn data_threshold_rejects_multi_column_or_non_finite_threshold() {
        let valid_query = QuerySpec {
            from: TableSlug::new("renovation-payments").unwrap(),
            joins: Vec::new(),
            filters: Vec::new(),
            group_by: Vec::new(),
            select: vec![SelectExpr::Sum {
                column: ColumnRef {
                    table: None,
                    column: ColumnOrSystem::User(ColumnName::new("amount").unwrap()),
                },
                alias: None,
            }],
            order_by: Vec::new(),
            include_archived: false,
            limit: Default::default(),
            offset: 0,
        };
        let ok = TriggerCondition::DataThreshold {
            query: valid_query.clone(),
            operator: ThresholdOp::Gt,
            threshold: 500_000.0,
            cooldown_hours: 24,
        };
        assert!(ok.validate(DeliveryMode::Push).is_ok());

        let nan = TriggerCondition::DataThreshold {
            query: valid_query,
            operator: ThresholdOp::Gt,
            threshold: f64::NAN,
            cooldown_hours: 24,
        };
        assert!(nan.validate(DeliveryMode::Push).is_err());
    }

    #[test]
    fn deadline_initial_eval_evaluates_immediately_when_slot_is_already_due() {
        let pref = NotificationPreference::default();
        let today = NaiveDate::from_ymd_opt(2027, 3, 10).unwrap();
        let after_deliver_time = Utc.with_ymd_and_hms(2027, 3, 10, 12, 0, 0).unwrap();
        let next = compute_initial_next_eval_at(
            &TriggerCondition::Deadline {
                due: today,
                lead_days: vec![1, 0],
            },
            after_deliver_time,
            &pref,
            None,
        )
        .unwrap();
        assert_eq!(next, Some(after_deliver_time));

        let future_due = NaiveDate::from_ymd_opt(2027, 3, 20).unwrap();
        let future_next = compute_initial_next_eval_at(
            &TriggerCondition::Deadline {
                due: future_due,
                lead_days: vec![2, 0],
            },
            after_deliver_time,
            &pref,
            None,
        )
        .unwrap();
        assert_eq!(
            future_next,
            Some(Utc.with_ymd_and_hms(2027, 3, 18, 9, 0, 0).unwrap())
        );
    }
}
