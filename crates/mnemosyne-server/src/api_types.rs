use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, NaiveDate, Utc};
use mnemosyne_core::{
    AttachmentRef, ChangeOp, ChangeSet, ChangeSetStatus, ChannelName, ClaimAttribution,
    ClarificationResponse, DeliveryMode, EntityAlias, EntryId, EntrySlug, EntryType, EntryTypeName,
    FieldName, LifecycleStatus, Line, LinkedRowRef, Text, TriggerConditionKind, TriggerStateFilter,
};
use mnemosyne_ingest::{IngestReport, SourceFormat};
use mnemosyne_notify::{
    AttentionEventRecord, BriefingReport, BriefingScope, CronSchedule, DeliveryTime, LeadDays,
    NotificationPreference, ReminderRecord, Trigger, TriggerCondition,
};
use mnemosyne_store::{
    ArchiveRowMode, AttachmentMeta, BacklinkView, EntryLinkView, EntryRecord, FieldHistoryRecord,
    QueryColumnInfo, TableRecord, TableRefLocation,
};
use mnemosyne_tables::{
    AlterTableOp, ColumnDef, ColumnName, QuerySpec, RowId, RowStatus, TableReviewPolicy, TableRow,
    TableSchema, TableSchemaFields, TableSlug, TableStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::paging::{PageInfo, PageOffset, PageSize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorResponse {
    pub code: String,
    pub error: String,
}

/// The page size of lists whose request does not name one; search uses its own.
pub const DEFAULT_PAGE_SIZE: usize = 50;

// ---------------------------------------------------------------------------
// Search

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchRequest {
    pub query: String,
    #[serde(default)]
    pub entry_types: Vec<EntryTypeName>,
    #[serde(default)]
    pub is_entity: Option<bool>,
    #[serde(default)]
    pub include_archived: bool,
    #[serde(default)]
    pub as_of_date: Option<NaiveDate>,
    #[serde(default)]
    pub limit: Option<PageSize>,
    #[serde(default)]
    pub offset: Option<PageOffset>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHitView {
    pub entry_id: EntryId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<EntrySlug>,
    pub entry_type: String,
    pub is_entity: bool,
    pub title: String,
    pub status: String,
    pub stale_after: Option<NaiveDate>,
    pub snippet: String,
    pub score: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResponse {
    pub hits: Vec<SearchHitView>,
    pub page: PageInfo,
}

// ---------------------------------------------------------------------------
// Entries & Entities (M1)

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntryView {
    pub entry_id: EntryId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<EntrySlug>,
    pub entry_type: String,
    pub is_entity: bool,
    pub title: String,
    pub status: String,
    pub sensitive: bool,
    pub attribution: ClaimAttribution,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_after: Option<NaiveDate>,
    pub fields: BTreeMap<String, Value>,
    pub sources: Vec<String>,
    pub aliases: Vec<String>,
    pub body: String,
    pub outgoing_links: Vec<EntryLinkView>,
    pub backlinks: Vec<BacklinkView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_into: Option<EntryId>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl EntryView {
    pub fn from_record(
        record: EntryRecord,
        outgoing_links: Vec<EntryLinkView>,
        backlinks: Vec<BacklinkView>,
    ) -> Self {
        Self {
            entry_id: record.entry_id,
            slug: record.slug,
            entry_type: record.entry_type.to_string(),
            is_entity: record.is_entity,
            title: record.title,
            status: record.status.as_str().to_owned(),
            sensitive: record.sensitive,
            attribution: record.attribution,
            author: record.author,
            stale_after: record.stale_after,
            fields: record.fields,
            sources: record.sources,
            aliases: record.aliases,
            body: record.body,
            outgoing_links,
            backlinks,
            merged_into: record.merged_into,
            created_at: record.created_at,
            updated_at: record.updated_at,
        }
    }
}

/// Lifecycle statuses allowed when creating a canonical entry (`active`, `contested`, `stale`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CreateEntryStatus {
    #[default]
    Active,
    Contested,
    Stale,
}

impl From<CreateEntryStatus> for LifecycleStatus {
    fn from(status: CreateEntryStatus) -> Self {
        match status {
            CreateEntryStatus::Active => Self::Active,
            CreateEntryStatus::Contested => Self::Contested,
            CreateEntryStatus::Stale => Self::Stale,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "CreateEntryFields", into = "CreateEntryFields")]
pub struct CreateEntryRequest {
    fields: CreateEntryFields,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateEntryFields {
    pub entry_type: EntryTypeName,
    pub title: Line,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<EntrySlug>,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub status: CreateEntryStatus,
    #[serde(default)]
    pub sensitive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<ClaimAttribution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<Line>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_after: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<FieldName, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<Line>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<EntityAlias>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_from: Option<NaiveDate>,
}

impl TryFrom<CreateEntryFields> for CreateEntryRequest {
    type Error = String;

    fn try_from(fields: CreateEntryFields) -> Result<Self, Self::Error> {
        Ok(Self { fields })
    }
}

impl From<CreateEntryRequest> for CreateEntryFields {
    fn from(request: CreateEntryRequest) -> Self {
        request.fields
    }
}

impl CreateEntryRequest {
    pub fn into_fields(self) -> CreateEntryFields {
        self.fields
    }
}

/// A change to a nullable field: a new value, or `null` to clear it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Patch<T> {
    Set(T),
    Clear,
}

impl<T> Patch<T> {
    pub fn into_option(self) -> Option<T> {
        match self {
            Self::Set(value) => Some(value),
            Self::Clear => None,
        }
    }
}

impl<T: Serialize> Serialize for Patch<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Set(value) => value.serialize(serializer),
            Self::Clear => serializer.serialize_none(),
        }
    }
}

fn patch<'de, D, T>(deserializer: D) -> Result<Option<Patch<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(match Option::<T>::deserialize(deserializer)? {
        Some(value) => Patch::Set(value),
        None => Patch::Clear,
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryStatus {
    Active,
    Contested,
    Stale,
    Archived,
}

impl From<EntryStatus> for LifecycleStatus {
    fn from(status: EntryStatus) -> Self {
        match status {
            EntryStatus::Active => Self::Active,
            EntryStatus::Contested => Self::Contested,
            EntryStatus::Stale => Self::Stale,
            EntryStatus::Archived => Self::Archived,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "UpdateEntryFields", into = "UpdateEntryFields")]
pub struct UpdateEntryRequest {
    fields: UpdateEntryFields,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateEntryFields {
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub slug: Option<Patch<EntrySlug>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_type: Option<EntryTypeName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<Line>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<EntryStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sensitive: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<ClaimAttribution>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub author: Option<Patch<Line>>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub stale_after: Option<Patch<NaiveDate>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<FieldName, Option<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<Line>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aliases: Option<Vec<EntityAlias>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_from: Option<NaiveDate>,
}

impl TryFrom<UpdateEntryFields> for UpdateEntryRequest {
    type Error = String;

    fn try_from(fields: UpdateEntryFields) -> Result<Self, Self::Error> {
        let unchanged = fields.slug.is_none()
            && fields.entry_type.is_none()
            && fields.title.is_none()
            && fields.body.is_none()
            && fields.status.is_none()
            && fields.sensitive.is_none()
            && fields.attribution.is_none()
            && fields.author.is_none()
            && fields.stale_after.is_none()
            && fields.fields.is_empty()
            && fields.sources.is_none()
            && fields.aliases.is_none();
        if unchanged {
            return Err("an update needs at least one changed field".to_owned());
        }
        Ok(Self { fields })
    }
}

impl From<UpdateEntryRequest> for UpdateEntryFields {
    fn from(request: UpdateEntryRequest) -> Self {
        request.fields
    }
}

impl UpdateEntryRequest {
    pub fn into_fields(self) -> UpdateEntryFields {
        self.fields
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteEntryQuery {
    #[serde(default)]
    pub hard: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeleteEntryMode {
    Archived,
    HardForgotten,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteEntryResponse {
    pub entry_id: EntryId,
    pub mode: DeleteEntryMode,
    pub dangling_links_from: Vec<EntryId>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveEntityQuery {
    pub query: Line,
    #[serde(default)]
    pub entry_type: Option<EntryTypeName>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "MergeEntitiesFields", into = "MergeEntitiesFields")]
pub struct MergeEntitiesRequest {
    fields: MergeEntitiesFields,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeEntitiesFields {
    pub source_id: EntryId,
    pub target_id: EntryId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_body: Option<String>,
}

impl TryFrom<MergeEntitiesFields> for MergeEntitiesRequest {
    type Error = String;

    fn try_from(fields: MergeEntitiesFields) -> Result<Self, Self::Error> {
        if fields.source_id == fields.target_id {
            return Err("`source_id` and `target_id` must be different".to_owned());
        }
        Ok(Self { fields })
    }
}

impl From<MergeEntitiesRequest> for MergeEntitiesFields {
    fn from(request: MergeEntitiesRequest) -> Self {
        request.fields
    }
}

impl MergeEntitiesRequest {
    pub fn into_fields(self) -> MergeEntitiesFields {
        self.fields
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergeEntitiesResponse {
    pub source_id: EntryId,
    pub target_id: EntryId,
    pub target: EntryView,
    pub merged_aliases: Vec<String>,
    pub updated_entries: Vec<EntryId>,
    pub links_rewritten: usize,
    pub table_rows_rewritten: usize,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntityHistoryQuery {
    #[serde(default)]
    pub field: Option<FieldName>,
    #[serde(default)]
    pub as_of: Option<NaiveDate>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntityHistoryResponse {
    pub entry_id: EntryId,
    pub records: Vec<FieldHistoryRecord>,
}

// ---------------------------------------------------------------------------
// Ingest (stubbed until M3 CapturePipeline)

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IngestRequest {
    pub source_kind: Line,
    pub source_reference: Line,
    #[serde(default)]
    pub format: SourceFormat,
    pub content: Text,
    #[serde(default)]
    pub captured_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub owner_names: Vec<Line>,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IngestJobView {
    pub job_id: String,
    pub state: String,
    pub source_kind: String,
    pub source_reference: String,
    pub parts_done: usize,
    pub parts_total: usize,
    pub cancel_requested: bool,
    pub report: Option<IngestReport>,
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IngestJobsQuery {
    #[serde(default)]
    pub limit: Option<PageSize>,
    #[serde(default)]
    pub offset: Option<PageOffset>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IngestJobsResponse {
    pub jobs: Vec<IngestJobView>,
    pub page: PageInfo,
}

// ---------------------------------------------------------------------------
// Notifications & Reminders (replaced by Triggers in M4)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreferenceOrigin {
    Default,
    Config,
    User,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationPreferenceView {
    pub preference: NotificationPreference,
    pub source: PreferenceOrigin,
    pub updated_at: Option<DateTime<Utc>>,
    pub available_channels: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotificationPreferenceUpdate {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub channels: Option<BTreeSet<ChannelName>>,
    #[serde(default)]
    pub lead_days: Option<LeadDays>,
    #[serde(default)]
    pub remind_on_due_date: Option<bool>,
    #[serde(default)]
    pub overdue_repeat_days: Option<u32>,
    #[serde(default)]
    pub overdue_horizon_days: Option<u32>,
    #[serde(default)]
    pub deliver_at: Option<DeliveryTime>,
    #[serde(default)]
    pub timezone: Option<chrono_tz::Tz>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemindersQueryParams {
    #[serde(default)]
    pub limit: Option<PageSize>,
    #[serde(default)]
    pub offset: Option<PageOffset>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageQuery {
    #[serde(default)]
    pub limit: Option<PageSize>,
    #[serde(default)]
    pub offset: Option<PageOffset>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListRemindersResponse {
    pub reminders: Vec<ReminderRecord>,
    pub page: PageInfo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionView {
    pub reminders_available: bool,
    pub entry_types: Vec<EntryType>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct WaitFor(chrono::Duration);

impl WaitFor {
    pub fn duration(self) -> chrono::Duration {
        self.0
    }
}

impl TryFrom<String> for WaitFor {
    type Error = String;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        let invalid = || format!("`{text}`: write a wait such as `10m`, `2h30m`, `3d` or `1w`");
        let mut total = chrono::Duration::zero();
        let mut digits = String::new();
        for character in text.trim().chars() {
            if character.is_ascii_digit() {
                digits.push(character);
                continue;
            }
            let amount: i64 = digits.parse().map_err(|_| invalid())?;
            digits.clear();
            total += match character {
                'm' => chrono::Duration::minutes(amount),
                'h' => chrono::Duration::hours(amount),
                'd' => chrono::Duration::days(amount),
                'w' => chrono::Duration::weeks(amount),
                _ => return Err(invalid()),
            };
        }
        if !digits.is_empty() || total < chrono::Duration::minutes(1) {
            return Err(invalid());
        }
        if total > chrono::Duration::days(366) {
            return Err(format!("`{text}`: a reminder is at most a year away"));
        }
        Ok(Self(total))
    }
}

impl From<WaitFor> for String {
    fn from(wait: WaitFor) -> Self {
        let minutes = wait.0.num_minutes();
        format!("{minutes}m")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReminderTime {
    In(WaitFor),
    At {
        at: chrono::NaiveDateTime,
        offset: Option<chrono::FixedOffset>,
        timezone: Option<chrono_tz::Tz>,
    },
    Cron {
        cron: CronSchedule,
        timezone: Option<chrono_tz::Tz>,
    },
    Due(NaiveDate),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "SetReminderFields", into = "SetReminderFields")]
pub struct SetReminderRequest {
    pub message: Line,
    pub time: ReminderTime,
    pub link: Option<String>,
    pub channels: BTreeSet<ChannelName>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetReminderFields {
    pub message: Line,
    #[serde(default, rename = "in", skip_serializing_if = "Option::is_none")]
    pub in_: Option<WaitFor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<CronSchedule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<chrono_tz::Tz>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<Line>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub channels: BTreeSet<ChannelName>,
}

impl TryFrom<SetReminderFields> for SetReminderRequest {
    type Error = String;

    fn try_from(fields: SetReminderFields) -> Result<Self, Self::Error> {
        let time = match (fields.in_, fields.at, fields.cron, fields.timezone) {
            (None, None, None, None) if let Some(due) = fields.due => ReminderTime::Due(due),
            (None, None, None, Some(_)) if fields.due.is_some() => {
                return Err("a deadline is read in your time zone; leave out `timezone`".to_owned());
            }
            _ if fields.due.is_some() => {
                return Err("give only one of `in`, `at`, `cron` and `due`".to_owned());
            }
            (Some(wait), None, None, None) => ReminderTime::In(wait),
            (Some(_), None, None, Some(_)) => {
                return Err("`timezone` goes with `at` or `cron`, not `in`".to_owned());
            }
            (None, Some(at), None, timezone) => {
                let at = at.trim();
                if let Ok(exact) = chrono::DateTime::parse_from_rfc3339(at) {
                    if timezone.is_some() {
                        return Err("`at` has an offset already; leave out `timezone`".to_owned());
                    }
                    ReminderTime::At {
                        at: exact.naive_local(),
                        offset: Some(*exact.offset()),
                        timezone: None,
                    }
                } else {
                    let local = chrono::NaiveDateTime::parse_from_str(at, "%Y-%m-%dT%H:%M")
                        .or_else(|_| chrono::NaiveDateTime::parse_from_str(at, "%Y-%m-%d %H:%M"))
                        .map_err(|_| {
                            format!(
                                "`at` `{at}`: write `2026-12-16T18:30`, optionally with an offset"
                            )
                        })?;
                    ReminderTime::At {
                        at: local,
                        offset: None,
                        timezone,
                    }
                }
            }
            (None, None, Some(cron), timezone) => ReminderTime::Cron { cron, timezone },
            (None, None, None, _) => {
                return Err(
                    "say when: `in` (`10m`), `at` (a time), `cron` (a schedule) or `due` (a deadline)".to_owned(),
                );
            }
            _ => return Err("give only one of `in`, `at`, `cron` and `due`".to_owned()),
        };
        Ok(Self {
            message: fields.message,
            time,
            link: fields.link.map(String::from),
            channels: fields.channels,
        })
    }
}

impl From<SetReminderRequest> for SetReminderFields {
    fn from(request: SetReminderRequest) -> Self {
        let mut fields = Self {
            message: request.message,
            in_: None,
            at: None,
            cron: None,
            due: None,
            timezone: None,
            link: request.link.and_then(|link| Line::new(&link).ok()),
            channels: request.channels,
        };
        match request.time {
            ReminderTime::In(wait) => fields.in_ = Some(wait),
            ReminderTime::At {
                at,
                offset,
                timezone,
            } => {
                fields.at = Some(match offset {
                    Some(offset) => at
                        .and_local_timezone(offset)
                        .single()
                        .map_or_else(|| at.to_string(), |exact| exact.to_rfc3339()),
                    None => at.format("%Y-%m-%dT%H:%M").to_string(),
                });
                fields.timezone = timezone;
            }
            ReminderTime::Cron { cron, timezone } => {
                fields.cron = Some(cron);
                fields.timezone = timezone;
            }
            ReminderTime::Due(due) => fields.due = Some(due),
        }
        fields
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnoozeRequest {
    #[serde(default, rename = "in")]
    pub in_: Option<WaitFor>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetReminderView {
    pub reminder_id: String,
    pub message: String,
    pub link: Option<String>,
    pub repeat: String,
    pub timezone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<NaiveDate>,
    pub next_fire_at: Option<DateTime<Utc>>,
    pub state: String,
    pub channels: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpcomingReminder {
    pub source: String,
    pub reminder_id: Option<String>,
    pub title: String,
    pub link: Option<String>,
    pub repeat: String,
    pub next_fire_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<NaiveDate>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpcomingQuery {
    #[serde(default)]
    pub link: Option<Line>,
    #[serde(default)]
    pub limit: Option<PageSize>,
    #[serde(default)]
    pub offset: Option<PageOffset>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpcomingRemindersResponse {
    pub reminders: Vec<UpcomingReminder>,
    pub page: PageInfo,
}

// ---------------------------------------------------------------------------
// Conversation

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConverseRole {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConverseTurn {
    pub role: ConverseRole,
    pub text: Text,
}

pub const MAX_CONVERSE_TURNS: usize = 60;

#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "ConverseFields")]
pub struct ConverseRequest {
    messages: Vec<ConverseTurn>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConverseFields {
    messages: Vec<ConverseTurn>,
}

impl TryFrom<ConverseFields> for ConverseRequest {
    type Error = String;

    fn try_from(fields: ConverseFields) -> Result<Self, Self::Error> {
        match fields.messages.last() {
            None => return Err("`messages` is empty".to_owned()),
            Some(last) if last.role != ConverseRole::User => {
                return Err("the last message must be the owner's (`role: user`)".to_owned());
            }
            Some(_) => {}
        }
        if fields.messages.len() > MAX_CONVERSE_TURNS {
            return Err(format!(
                "at most {MAX_CONVERSE_TURNS} messages; drop the oldest"
            ));
        }
        Ok(Self {
            messages: fields.messages,
        })
    }
}

impl ConverseRequest {
    pub fn messages(&self) -> &[ConverseTurn] {
        &self.messages
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentActionView {
    pub tool: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConverseResponse {
    pub reply: String,
    pub actions: Vec<AgentActionView>,
}

// ---------------------------------------------------------------------------
// Relational Tables, Attachments & Entity Dossier (M2)

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListTablesQuery {
    #[serde(default)]
    pub include_archived: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableView {
    pub slug: TableSlug,
    pub title: String,
    pub description: String,
    pub sensitive: bool,
    pub review_policy: TableReviewPolicy,
    pub columns: Vec<ColumnDef>,
    pub status: TableStatus,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<TableRecord> for TableView {
    fn from(record: TableRecord) -> Self {
        Self {
            slug: record.schema.slug,
            title: record.schema.title.as_str().to_owned(),
            description: record.schema.description,
            sensitive: record.schema.sensitive,
            review_policy: record.schema.review_policy,
            columns: record.schema.columns,
            status: record.schema.status,
            created_at: record.created_at,
            updated_at: record.updated_at,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListTablesResponse {
    pub tables: Vec<TableView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "CreateTableFields", into = "CreateTableFields")]
pub struct CreateTableRequest {
    schema: TableSchema,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateTableFields {
    pub slug: TableSlug,
    pub title: Line,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub sensitive: bool,
    #[serde(default)]
    pub review_policy: TableReviewPolicy,
    pub columns: Vec<ColumnDef>,
}

impl TryFrom<CreateTableFields> for CreateTableRequest {
    type Error = String;

    fn try_from(fields: CreateTableFields) -> Result<Self, Self::Error> {
        let schema = TableSchema::from_fields(TableSchemaFields {
            slug: fields.slug,
            title: fields.title,
            description: fields.description,
            sensitive: fields.sensitive,
            review_policy: fields.review_policy,
            columns: fields.columns,
            status: TableStatus::Active,
        })
        .map_err(|error| error.to_string())?;
        Ok(Self { schema })
    }
}

impl From<CreateTableRequest> for CreateTableFields {
    fn from(request: CreateTableRequest) -> Self {
        Self {
            slug: request.schema.slug,
            title: request.schema.title,
            description: request.schema.description,
            sensitive: request.schema.sensitive,
            review_policy: request.schema.review_policy,
            columns: request.schema.columns,
        }
    }
}

impl CreateTableRequest {
    pub fn into_schema(self) -> TableSchema {
        self.schema
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "AlterTableFields", into = "AlterTableFields")]
pub struct AlterTableRequest {
    ops: Vec<AlterTableOp>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlterTableFields {
    pub ops: Vec<AlterTableOp>,
}

impl TryFrom<AlterTableFields> for AlterTableRequest {
    type Error = String;

    fn try_from(fields: AlterTableFields) -> Result<Self, Self::Error> {
        if fields.ops.is_empty() {
            return Err("`ops` must contain at least one alter operation".to_owned());
        }
        Ok(Self { ops: fields.ops })
    }
}

impl From<AlterTableRequest> for AlterTableFields {
    fn from(request: AlterTableRequest) -> Self {
        Self { ops: request.ops }
    }
}

impl AlterTableRequest {
    pub fn into_ops(self) -> Vec<AlterTableOp> {
        self.ops
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableRowView {
    pub row_id: RowId,
    pub table_slug: TableSlug,
    pub status: RowStatus,
    pub cells: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<TableRow> for TableRowView {
    fn from(row: TableRow) -> Self {
        let cells = row.cells_as_json();
        Self {
            row_id: row.row_id,
            table_slug: row.table_slug,
            status: row.status,
            cells,
            source: row.source,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InsertRowRequest {
    pub cells: BTreeMap<ColumnName, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Line>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "UpdateRowFields", into = "UpdateRowFields")]
pub struct UpdateRowRequest {
    fields: UpdateRowFields,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateRowFields {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cells: BTreeMap<ColumnName, Option<Value>>,
    #[serde(
        default,
        deserialize_with = "patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub source: Option<Patch<Line>>,
}

impl TryFrom<UpdateRowFields> for UpdateRowRequest {
    type Error = String;

    fn try_from(fields: UpdateRowFields) -> Result<Self, Self::Error> {
        if fields.cells.is_empty() && fields.source.is_none() {
            return Err("row update needs at least one changed cell or `source`".to_owned());
        }
        Ok(Self { fields })
    }
}

impl From<UpdateRowRequest> for UpdateRowFields {
    fn from(request: UpdateRowRequest) -> Self {
        request.fields
    }
}

impl UpdateRowRequest {
    pub fn into_fields(self) -> UpdateRowFields {
        self.fields
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveRowQuery {
    #[serde(default)]
    pub hard: bool,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveRowResponse {
    pub table_slug: TableSlug,
    pub row_id: RowId,
    pub mode: ArchiveRowMode,
    pub referencing_rows: Vec<TableRefLocation>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableQueryResponse {
    pub columns: Vec<QueryColumnInfo>,
    pub rows: Vec<BTreeMap<String, Value>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DossierBacklinkedNoteView {
    pub entry: EntryView,
    pub link_kinds: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DossierTableSliceView {
    pub table: TableSchema,
    pub rows: Vec<TableRowView>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntityDossierResponse {
    pub entry: EntryView,
    pub field_history: Vec<FieldHistoryRecord>,
    pub backlinked_notes: Vec<DossierBacklinkedNoteView>,
    pub table_slices: Vec<DossierTableSliceView>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachmentParams {
    #[serde(default)]
    pub filename: Option<Line>,
    #[serde(default)]
    pub mime: Option<Line>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentUploadResponse {
    pub attachment_ref: AttachmentRef,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    pub mime: String,
    pub extension: String,
    pub byte_length: usize,
    pub created_at: DateTime<Utc>,
}

impl From<AttachmentMeta> for AttachmentUploadResponse {
    fn from(meta: AttachmentMeta) -> Self {
        Self {
            attachment_ref: meta.attachment_ref,
            sha256: meta.sha256,
            filename: meta.filename,
            mime: meta.mime,
            extension: meta.extension,
            byte_length: meta.byte_length,
            created_at: meta.created_at,
        }
    }
}

// ---------------------------------------------------------------------------
// Capture & Atomic ChangeSets (M3)

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureRequest {
    pub source_kind: Line,
    pub source_reference: Line,
    #[serde(default)]
    pub format: SourceFormat,
    pub content: Text,
    #[serde(default)]
    pub attachment_refs: Vec<AttachmentRef>,
    #[serde(default)]
    pub captured_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub owner_names: Vec<Line>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sensitive: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListChangeSetsQuery {
    #[serde(default)]
    pub status: Option<ChangeSetStatus>,
    #[serde(default)]
    pub limit: Option<PageSize>,
    #[serde(default)]
    pub offset: Option<PageOffset>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListChangeSetsResponse {
    pub changesets: Vec<ChangeSet>,
    pub page: PageInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "ResolveChangeSetFields", into = "ResolveChangeSetFields")]
pub struct ResolveChangeSetRequest {
    answers: Vec<ClarificationResponse>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveChangeSetFields {
    pub answers: Vec<ClarificationResponse>,
}

impl TryFrom<ResolveChangeSetFields> for ResolveChangeSetRequest {
    type Error = String;

    fn try_from(fields: ResolveChangeSetFields) -> Result<Self, Self::Error> {
        if fields.answers.is_empty() {
            return Err("`answers` must contain at least one clarification answer".to_owned());
        }
        let mut seen = BTreeSet::new();
        for item in &fields.answers {
            if !seen.insert(item.question_id.as_str()) {
                return Err(format!(
                    "duplicate answer for question `{}`",
                    item.question_id
                ));
            }
        }
        Ok(Self {
            answers: fields.answers,
        })
    }
}

impl From<ResolveChangeSetRequest> for ResolveChangeSetFields {
    fn from(request: ResolveChangeSetRequest) -> Self {
        Self {
            answers: request.answers,
        }
    }
}

impl ResolveChangeSetRequest {
    pub fn into_answers(self) -> Vec<ClarificationResponse> {
        self.answers
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitChangeSetRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_operations: Option<Vec<ChangeOp>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RejectChangeSetRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<Line>,
}

// ---------------------------------------------------------------------------
// Unified Triggers & Attention (M4)

const MAX_TRIGGER_LINKED_ENTITIES: usize = 64;
const MAX_TRIGGER_CHANNELS: usize = 8;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "CreateTriggerFields", into = "CreateTriggerFields")]
pub struct CreateTriggerRequest {
    fields: CreateTriggerFields,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateTriggerFields {
    pub title: Line,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub condition: TriggerCondition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_mode: Option<DeliveryMode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_entities: Vec<EntryId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_row: Option<LinkedRowRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_entity_id: Option<EntryId>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub channels: BTreeSet<ChannelName>,
}

impl TryFrom<CreateTriggerFields> for CreateTriggerRequest {
    type Error = String;

    fn try_from(fields: CreateTriggerFields) -> Result<Self, Self::Error> {
        let mode = fields
            .delivery_mode
            .unwrap_or_else(|| fields.condition.default_delivery_mode());
        fields
            .condition
            .validate(mode)
            .map_err(|error| error.to_string())?;
        if fields.linked_entities.len() > MAX_TRIGGER_LINKED_ENTITIES {
            return Err(format!(
                "at most {MAX_TRIGGER_LINKED_ENTITIES} linked_entities are allowed"
            ));
        }
        if fields.channels.len() > MAX_TRIGGER_CHANNELS {
            return Err(format!(
                "at most {MAX_TRIGGER_CHANNELS} channels are allowed"
            ));
        }
        Ok(Self { fields })
    }
}

impl From<CreateTriggerRequest> for CreateTriggerFields {
    fn from(request: CreateTriggerRequest) -> Self {
        request.fields
    }
}

impl CreateTriggerRequest {
    pub fn into_fields(self) -> CreateTriggerFields {
        self.fields
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListTriggersQuery {
    #[serde(default)]
    pub state: Option<TriggerStateFilter>,
    #[serde(default)]
    pub condition_kind: Option<TriggerConditionKind>,
    #[serde(default)]
    pub context_entity_id: Option<EntryId>,
    #[serde(default)]
    pub limit: Option<PageSize>,
    #[serde(default)]
    pub offset: Option<PageOffset>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListTriggersResponse {
    pub triggers: Vec<Trigger>,
    pub page: PageInfo,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TriggerDetailView {
    #[serde(flatten)]
    pub trigger: Trigger,
    pub events: Vec<AttentionEventRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnoozeTarget {
    Until(DateTime<Utc>),
    In(WaitFor),
    DefaultWait,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(try_from = "SnoozeTriggerFields", into = "SnoozeTriggerFields")]
pub struct SnoozeTriggerRequest {
    target: Option<SnoozeTarget>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnoozeTriggerFields {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<DateTime<Utc>>,
    #[serde(default, rename = "in", skip_serializing_if = "Option::is_none")]
    pub in_: Option<WaitFor>,
}

impl TryFrom<SnoozeTriggerFields> for SnoozeTriggerRequest {
    type Error = String;

    fn try_from(fields: SnoozeTriggerFields) -> Result<Self, Self::Error> {
        let target = match (fields.until, fields.in_) {
            (Some(_), Some(_)) => {
                return Err("provide either `until` or `in`, not both".to_owned());
            }
            (Some(until), None) => Some(SnoozeTarget::Until(until)),
            (None, Some(wait)) => Some(SnoozeTarget::In(wait)),
            (None, None) => Some(SnoozeTarget::DefaultWait),
        };
        Ok(Self { target })
    }
}

impl From<SnoozeTriggerRequest> for SnoozeTriggerFields {
    fn from(request: SnoozeTriggerRequest) -> Self {
        match request.target {
            Some(SnoozeTarget::Until(until)) => Self {
                until: Some(until),
                in_: None,
            },
            Some(SnoozeTarget::In(wait)) => Self {
                until: None,
                in_: Some(wait),
            },
            Some(SnoozeTarget::DefaultWait) | None => Self::default(),
        }
    }
}

impl SnoozeTriggerRequest {
    pub fn resolve_until(&self, now: DateTime<Utc>) -> DateTime<Utc> {
        match self.target {
            Some(SnoozeTarget::Until(until)) => until,
            Some(SnoozeTarget::In(wait)) => now + wait.duration(),
            Some(SnoozeTarget::DefaultWait) | None => now + chrono::Duration::minutes(10),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BriefingQuery {
    #[serde(default)]
    pub entity_id: Option<EntryId>,
    #[serde(default)]
    pub scope: BriefingScope,
}

// ---------------------------------------------------------------------------
// Unified Query, Analysis & Privacy-Aware Read Routing (M5)

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskRequest {
    pub question: Text,
    #[serde(default)]
    pub allow_raw_fallback: bool,
    #[serde(default)]
    pub as_of: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sensitive: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "AnalyzeFields", into = "AnalyzeFields")]
pub struct AnalyzeRequest {
    fields: AnalyzeFields,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "preset", rename_all = "snake_case", deny_unknown_fields)]
pub enum AnalyzeFields {
    EntityDossierBrief {
        entity_id: EntryId,
        #[serde(default)]
        allow_raw_fallback: bool,
    },
    BudgetVsActual {
        payments_table: TableSlug,
        budget_table: TableSlug,
        group_by_column: ColumnName,
        amount_column: ColumnName,
        budget_column: ColumnName,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_date: Option<NaiveDate>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_date: Option<NaiveDate>,
        #[serde(default)]
        allow_raw_fallback: bool,
    },
    SelfPatterns {
        from_date: NaiveDate,
        to_date: NaiveDate,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        include_tables: Vec<TableSlug>,
        #[serde(default)]
        allow_raw_fallback: bool,
    },
}

impl TryFrom<AnalyzeFields> for AnalyzeRequest {
    type Error = String;

    fn try_from(fields: AnalyzeFields) -> Result<Self, Self::Error> {
        match &fields {
            AnalyzeFields::BudgetVsActual {
                from_date: Some(from),
                to_date: Some(to),
                ..
            } if from > to => {
                return Err("`from_date` must be on or before `to_date`".to_owned());
            }
            AnalyzeFields::SelfPatterns {
                from_date, to_date, ..
            } if from_date > to_date => {
                return Err("`from_date` must be on or before `to_date`".to_owned());
            }
            _ => {}
        }
        Ok(Self { fields })
    }
}

impl From<AnalyzeRequest> for AnalyzeFields {
    fn from(request: AnalyzeRequest) -> Self {
        request.fields
    }
}

impl AnalyzeRequest {
    pub fn into_fields(self) -> AnalyzeFields {
        self.fields
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Citation {
    Row {
        id: RowId,
        table: TableSlug,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    Entry {
        id: EntryId,
        title: String,
        entry_type: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetrievalSummary {
    pub table_queries_run: usize,
    pub table_rows_returned: usize,
    pub dossiers_loaded: usize,
    pub briefings_loaded: usize,
    pub searches_run: usize,
    pub search_hits_returned: usize,
    pub entries_loaded: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawTableQueryResult {
    pub spec: QuerySpec,
    pub sensitive: bool,
    pub result: TableQueryResponse,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RawRetrievalResults {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub table_results: Vec<RawTableQueryResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dossiers: Vec<EntityDossierResponse>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub briefings: Vec<BriefingReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub searches: Vec<Vec<SearchHitView>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<EntryView>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorldAnalysisResponse {
    pub answer: Option<String>,
    pub citations: Vec<Citation>,
    pub retrieval_summary: RetrievalSummary,
    pub sensitive_data_touched: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthesis_skipped_reason: Option<String>,
    pub raw_results: RawRetrievalResults,
}

// ---------------------------------------------------------------------------
// Obsidian / OKF / JSON Export (M6)

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportOptions {
    #[serde(default)]
    pub include_archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportedFile {
    pub relative_path: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObsidianExportBundle {
    pub generated_at: DateTime<Utc>,
    pub entry_count: usize,
    pub table_count: usize,
    pub files: Vec<ExportedFile>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonExportSnapshot {
    pub version: u32,
    pub exported_at: DateTime<Utc>,
    pub entries: Vec<EntryView>,
    pub table_schemas: Vec<TableView>,
    pub tables: BTreeMap<String, Vec<TableRowView>>,
    pub triggers: Vec<Trigger>,
    pub changesets: Vec<ChangeSet>,
}
