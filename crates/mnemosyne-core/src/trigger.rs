//! Pure trigger domain primitives shared across core, notify, store, and server.
//! Zero I/O lives here.

use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::checked::{RowId, TableSlug};

/// How a trigger surfaces attention to the owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMode {
    Push,
    Digest,
    PullOnly,
}

impl DeliveryMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Push => "push",
            Self::Digest => "digest",
            Self::PullOnly => "pull_only",
        }
    }
}

impl fmt::Display for DeliveryMode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for DeliveryMode {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text.trim() {
            "push" => Ok(Self::Push),
            "digest" => Ok(Self::Digest),
            "pull_only" => Ok(Self::PullOnly),
            other => Err(format!("unknown delivery mode `{other}`")),
        }
    }
}

/// Lifecycle state of a unified trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TriggerState {
    Armed,
    Fired,
    Snoozed { until: DateTime<Utc> },
    Done,
    Dismissed,
}

impl TriggerState {
    pub fn kind_str(self) -> &'static str {
        match self {
            Self::Armed => "armed",
            Self::Fired => "fired",
            Self::Snoozed { .. } => "snoozed",
            Self::Done => "done",
            Self::Dismissed => "dismissed",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Dismissed)
    }
}

/// Query filter for trigger state (`GET /v1/triggers?state=...`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerStateFilter {
    Armed,
    Fired,
    Snoozed,
    Done,
    Dismissed,
}

impl TriggerStateFilter {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Armed => "armed",
            Self::Fired => "fired",
            Self::Snoozed => "snoozed",
            Self::Done => "done",
            Self::Dismissed => "dismissed",
        }
    }
}

impl FromStr for TriggerStateFilter {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text.trim() {
            "armed" => Ok(Self::Armed),
            "fired" => Ok(Self::Fired),
            "snoozed" => Ok(Self::Snoozed),
            "done" => Ok(Self::Done),
            "dismissed" => Ok(Self::Dismissed),
            other => Err(format!("unknown trigger state `{other}`")),
        }
    }
}

/// Discriminant for [`mnemosyne_notify::TriggerCondition`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerConditionKind {
    Once,
    Cron,
    Deadline,
    DataDateRelative,
    DataThreshold,
    Drift,
    Context,
}

impl TriggerConditionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Cron => "cron",
            Self::Deadline => "deadline",
            Self::DataDateRelative => "data_date_relative",
            Self::DataThreshold => "data_threshold",
            Self::Drift => "drift",
            Self::Context => "context",
        }
    }
}

impl fmt::Display for TriggerConditionKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for TriggerConditionKind {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text.trim() {
            "once" => Ok(Self::Once),
            "cron" => Ok(Self::Cron),
            "deadline" => Ok(Self::Deadline),
            "data_date_relative" => Ok(Self::DataDateRelative),
            "data_threshold" => Ok(Self::DataThreshold),
            "drift" => Ok(Self::Drift),
            "context" => Ok(Self::Context),
            other => Err(format!("unknown trigger condition kind `{other}`")),
        }
    }
}

/// Scalar comparison operator for `DataThreshold` triggers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThresholdOp {
    Gt,
    Gte,
    Lt,
    Lte,
    Eq,
}

impl ThresholdOp {
    pub fn evaluate(self, actual: f64, threshold: f64) -> bool {
        match self {
            Self::Gt => actual > threshold,
            Self::Gte => actual >= threshold,
            Self::Lt => actual < threshold,
            Self::Lte => actual <= threshold,
            Self::Eq => (actual - threshold).abs() <= 1e-9 * threshold.abs().max(1.0),
        }
    }
}

/// Kind of entity/tag context for `PullOnly` context triggers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextKind {
    Person,
    Project,
    Place,
    Tag,
}

/// Concrete `(table, row_id)` link attached to a trigger or attention event.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkedRowRef {
    pub table: TableSlug,
    pub row_id: RowId,
}
