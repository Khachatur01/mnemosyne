//! Atomic `ChangeSet` domain model: operations, intra-bundle `$temp_ref`s,
//! clarification questions/answers, and inverse undo snapshots.
//!
//! Pure domain types only — zero I/O.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::checked::{
    ChangeSetId, ColumnName, EntityAlias, EntryId, EntrySlug, EntryTypeName, FieldName, Line,
    RowId, TableSlug, TempRef, TriggerId,
};
use crate::claim::ClaimAttribution;
use crate::lifecycle::LifecycleStatus;
use crate::trigger::DeliveryMode;

/// Lifecycle state of a capture [`ChangeSet`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeSetStatus {
    NeedsClarification,
    PendingReview,
    Applied,
    Reverted,
    Rejected,
}

impl ChangeSetStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NeedsClarification => "needs_clarification",
            Self::PendingReview => "pending_review",
            Self::Applied => "applied",
            Self::Reverted => "reverted",
            Self::Rejected => "rejected",
        }
    }
}

impl fmt::Display for ChangeSetStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for ChangeSetStatus {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "needs_clarification" => Ok(Self::NeedsClarification),
            "pending_review" => Ok(Self::PendingReview),
            "applied" => Ok(Self::Applied),
            "reverted" => Ok(Self::Reverted),
            "rejected" => Ok(Self::Rejected),
            other => Err(format!("unknown changeset status `{other}`")),
        }
    }
}

/// Target of an entity-referencing operation: an existing [`EntryId`], an
/// intra-bundle [`TempRef`] (`$new_person_1`), or an unresolved mention awaiting
/// clarification.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum EntityTarget {
    Entry(EntryId),
    Temp(TempRef),
    Unresolved(Line),
}

impl EntityTarget {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("entity target cannot be empty".to_owned());
        }
        if trimmed.starts_with("ent_") {
            return EntryId::new(trimmed)
                .map(Self::Entry)
                .map_err(|error| error.to_string());
        }
        if trimmed.starts_with('$') {
            return TempRef::new(trimmed)
                .map(Self::Temp)
                .map_err(|error| error.to_string());
        }
        Line::new(trimmed)
            .map(Self::Unresolved)
            .map_err(|error| error.to_string())
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Entry(id) => id.as_str(),
            Self::Temp(temp_ref) => temp_ref.as_str(),
            Self::Unresolved(mention) => mention.as_str(),
        }
    }
}

impl fmt::Display for EntityTarget {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl TryFrom<String> for EntityTarget {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<EntityTarget> for String {
    fn from(target: EntityTarget) -> Self {
        target.as_str().to_owned()
    }
}

/// Target of a row-referencing operation: an existing [`RowId`] or an
/// intra-bundle [`TempRef`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum RowTarget {
    Row(RowId),
    Temp(TempRef),
}

impl RowTarget {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.starts_with('$') {
            TempRef::new(trimmed)
                .map(Self::Temp)
                .map_err(|error| error.to_string())
        } else {
            RowId::new(trimmed)
                .map(Self::Row)
                .map_err(|error| error.to_string())
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Row(id) => id.as_str(),
            Self::Temp(temp_ref) => temp_ref.as_str(),
        }
    }
}

impl fmt::Display for RowTarget {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl TryFrom<String> for RowTarget {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<RowTarget> for String {
    fn from(target: RowTarget) -> Self {
        target.as_str().to_owned()
    }
}

/// Row target attached to a [`ChangeOp::CreateTrigger`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkedRowTarget {
    pub table: TableSlug,
    pub row_id: RowTarget,
}

fn default_attribution() -> ClaimAttribution {
    ClaimAttribution::StatedByOwner
}

/// One atomic mutation inside a [`ChangeSet`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum ChangeOp {
    CreateEntity {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        temp_ref: Option<TempRef>,
        entry_type: EntryTypeName,
        title: Line,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slug: Option<EntrySlug>,
        #[serde(default)]
        body: String,
        #[serde(default)]
        sensitive: bool,
        #[serde(default = "default_attribution")]
        attribution: ClaimAttribution,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author: Option<Line>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stale_after: Option<NaiveDate>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        fields: BTreeMap<FieldName, Value>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        aliases: Vec<EntityAlias>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sources: Vec<Line>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        valid_from: Option<NaiveDate>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        quotes: Vec<String>,
    },
    UpdateEntity {
        target: EntityTarget,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<Line>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body_append: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body_replace: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sensitive: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stale_after: Option<NaiveDate>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        fields: BTreeMap<FieldName, Option<Value>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        add_aliases: Vec<EntityAlias>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        add_sources: Vec<Line>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        valid_from: Option<NaiveDate>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        quotes: Vec<String>,
    },
    CreateNote {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        temp_ref: Option<TempRef>,
        entry_type: EntryTypeName,
        title: Line,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slug: Option<EntrySlug>,
        #[serde(default)]
        body: String,
        #[serde(default)]
        sensitive: bool,
        #[serde(default = "default_attribution")]
        attribution: ClaimAttribution,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author: Option<Line>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stale_after: Option<NaiveDate>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        fields: BTreeMap<FieldName, Value>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        links: Vec<EntityTarget>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sources: Vec<Line>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        quotes: Vec<String>,
    },
    InsertRow {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        temp_ref: Option<TempRef>,
        table: TableSlug,
        cells: BTreeMap<ColumnName, Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<Line>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        quotes: Vec<String>,
    },
    UpdateRow {
        table: TableSlug,
        row_id: RowTarget,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        cells: BTreeMap<ColumnName, Option<Value>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<Option<Line>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        quotes: Vec<String>,
    },
    /// Create a unified trigger (`Once`, `Cron`, `Deadline`, `DataDateRelative`,
    /// `DataThreshold`, `Drift`, or `Context`) atomically inside the `ChangeSet`.
    CreateTrigger {
        title: Line,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
        condition: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delivery_mode: Option<DeliveryMode>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        linked_entities: Vec<EntityTarget>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        linked_row: Option<LinkedRowTarget>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context_entity: Option<EntityTarget>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        quotes: Vec<String>,
    },
}

/// Candidate option shown to the owner for an [`ClarificationKind::AmbiguousEntity`] question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClarificationOption {
    pub entry_id: EntryId,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// What is ambiguous or missing in a [`ChangeSet`] before it can be applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum ClarificationKind {
    AmbiguousEntity {
        mention: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_type: Option<EntryTypeName>,
        candidates: Vec<ClarificationOption>,
    },
    MissingField {
        op_index: usize,
        field: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        table: Option<TableSlug>,
    },
    ConfirmNewEntity {
        mention: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposed_type: Option<EntryTypeName>,
    },
}

/// One question attached to a [`ChangeSet`] in [`ChangeSetStatus::NeedsClarification`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClarificationQuestion {
    pub question_id: String,
    pub op_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    pub prompt: String,
    pub kind: ClarificationKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<ClarificationAnswer>,
}

/// Owner answer resolving one [`ClarificationQuestion`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum ClarificationAnswer {
    SelectEntity {
        entry_id: EntryId,
    },
    CreateNewEntity {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<Line>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        entry_type: Option<EntryTypeName>,
    },
    ProvideField {
        value: Value,
    },
    SkipOperation,
}

/// One item submitted to `resolve_changeset`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClarificationResponse {
    pub question_id: String,
    pub answer: ClarificationAnswer,
}

/// Exact snapshot of an `entries` row for atomic undo conflict detection & restore.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntrySnapshot {
    pub entry_id: EntryId,
    pub slug: Option<EntrySlug>,
    pub entry_type: EntryTypeName,
    pub is_entity: bool,
    pub title: String,
    pub status: LifecycleStatus,
    pub sensitive: bool,
    pub attribution: ClaimAttribution,
    pub author: Option<String>,
    pub stale_after: Option<NaiveDate>,
    pub fields: BTreeMap<String, Value>,
    pub sources: Vec<String>,
    pub aliases: Vec<String>,
    pub body: String,
    pub token_count: usize,
    pub merged_into: Option<EntryId>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryAliasSnapshot {
    pub alias_normalized: String,
    pub alias_kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldHistorySnapshot {
    pub history_id: i64,
    pub field_name: String,
    pub value_json: String,
    pub valid_from: Option<String>,
    pub valid_to: Option<String>,
    pub source: Option<String>,
    pub recorded_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryLinkSnapshot {
    pub target_id: String,
    pub label: Option<String>,
    pub link_kind: String,
    pub position: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntryTermSnapshot {
    pub term: String,
    pub weighted_frequency: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryEmbeddingSnapshot {
    pub dimensions: i64,
    pub vector_le: Vec<u8>,
}

/// Exact snapshot of a `tbl_<slug>` row for atomic undo conflict detection & restore.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RowSnapshot {
    pub row_id: RowId,
    pub table_slug: TableSlug,
    pub status: String,
    pub cells: BTreeMap<String, Value>,
    pub source: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Inverse record for one operation applied by a [`ChangeSet`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UndoRecord {
    CreatedEntry {
        after: EntrySnapshot,
    },
    UpdatedEntry {
        entry_id: EntryId,
        before: Box<EntrySnapshot>,
        before_aliases: Vec<EntryAliasSnapshot>,
        before_field_history: Vec<FieldHistorySnapshot>,
        before_links: Vec<EntryLinkSnapshot>,
        before_terms: Vec<EntryTermSnapshot>,
        before_embedding: Option<EntryEmbeddingSnapshot>,
        after: Box<EntrySnapshot>,
    },
    InsertedRow {
        table: TableSlug,
        after: RowSnapshot,
    },
    UpdatedRow {
        table: TableSlug,
        row_id: RowId,
        before: RowSnapshot,
        after: RowSnapshot,
    },
    CreatedTrigger {
        trigger_id: TriggerId,
        after_json: Value,
    },
}

/// Full atomic undo log recorded on `commit_changeset`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UndoLog {
    pub applied_at: DateTime<Utc>,
    pub records: Vec<UndoRecord>,
}

/// Full `ChangeSet` record persisted in `memory.turso`'s `changesets` table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChangeSet {
    pub id: ChangeSetId,
    pub status: ChangeSetStatus,
    pub source_kind: String,
    pub source_reference: String,
    pub raw_archive_hash: String,
    pub summary: String,
    pub operations: Vec<ChangeOp>,
    pub clarifications: Vec<ClarificationQuestion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo_log: Option<UndoLog>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn changeset_ops_and_targets_validate_strictly() {
        let entry_id = EntryId::from_parts(1_735_000_000_000, [0x11; 10]);
        let row_id = RowId::from_parts(1_735_000_000_000, [0x22; 10]);

        assert_eq!(
            EntityTarget::parse(entry_id.as_str()).unwrap(),
            EntityTarget::Entry(entry_id.clone())
        );
        assert_eq!(
            EntityTarget::parse("$new_person_1").unwrap(),
            EntityTarget::Temp(TempRef::new("$new_person_1").unwrap())
        );
        assert_eq!(
            EntityTarget::parse("Aram").unwrap(),
            EntityTarget::Unresolved(Line::new("Aram").unwrap())
        );
        assert!(EntityTarget::parse("ent_invalid").is_err());
        assert!(EntityTarget::parse("$1bad").is_err());

        assert_eq!(
            RowTarget::parse(row_id.as_str()).unwrap(),
            RowTarget::Row(row_id)
        );
        assert_eq!(
            RowTarget::parse("$new_row_1").unwrap(),
            RowTarget::Temp(TempRef::new("$new_row_1").unwrap())
        );
        assert!(RowTarget::parse("not_a_row").is_err());

        let op: ChangeOp = serde_json::from_value(json!({
            "op": "insert_row",
            "temp_ref": "$row_1",
            "table": "salary-history",
            "cells": {
                "person_id": "$new_person_1",
                "amount": 120000
            },
            "quotes": ["Aram starts at $120k"]
        }))
        .unwrap();
        assert!(matches!(op, ChangeOp::InsertRow { .. }));

        // Unknown fields on ChangeOp must be rejected.
        assert!(
            serde_json::from_value::<ChangeOp>(json!({
                "op": "insert_row",
                "table": "salary-history",
                "cells": {},
                "bogus": true
            }))
            .is_err()
        );
    }

    #[test]
    fn changeset_status_round_trips() {
        for status in [
            ChangeSetStatus::NeedsClarification,
            ChangeSetStatus::PendingReview,
            ChangeSetStatus::Applied,
            ChangeSetStatus::Reverted,
            ChangeSetStatus::Rejected,
        ] {
            assert_eq!(status.as_str().parse::<ChangeSetStatus>(), Ok(status));
        }
        assert!("unknown".parse::<ChangeSetStatus>().is_err());
    }
}
