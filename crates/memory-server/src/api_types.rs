use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, NaiveDate, Utc};
use memory_core::{ClaimAttribution, SpaceId};
use memory_ingest::{DuplicateReason, IngestReport, SourceFormat};
use memory_notify::{DeliveryTime, NotificationPreference, ReminderRecord};
use memory_policy::{Operation, Principal, SpaceRole};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorResponse {
    pub code: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchRequest {
    pub query: String,
    #[serde(default)]
    pub spaces: Vec<SpaceId>,
    #[serde(default)]
    pub entry_types: Vec<String>,
    #[serde(default)]
    pub include_inbox: bool,
    #[serde(default)]
    pub include_archived: bool,
    #[serde(default)]
    pub as_of_date: Option<NaiveDate>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHitView {
    pub space_id: SpaceId,
    pub path: String,
    pub entry_type: String,
    pub title: Option<String>,
    pub status: String,
    pub stale_after: Option<NaiveDate>,
    pub snippet: String,
    pub score: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResponse {
    pub spaces_searched: Vec<SpaceId>,
    pub hits: Vec<SearchHitView>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntryView {
    pub space_id: SpaceId,
    pub path: String,
    pub entry_type: String,
    pub title: Option<String>,
    pub status: String,
    pub stale_after: Option<NaiveDate>,
    pub author: Option<String>,
    pub attribution: Option<ClaimAttribution>,
    pub sources: Vec<String>,
    pub extra: BTreeMap<String, Value>,
    pub body: String,
    pub outgoing_links: Vec<String>,
    pub backlinks: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteInboxRequest {
    pub entry_type: String,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub attribution: Option<ClaimAttribution>,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub target_path: Option<String>,
    #[serde(default)]
    pub stale_after: Option<NaiveDate>,
    #[serde(default)]
    pub due: Option<NaiveDate>,
    #[serde(default)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalOutcome {
    /// Written to the inbox for review.
    Proposed,
    /// Not written: the space already holds this knowledge.
    Duplicate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteInboxResponse {
    pub space_id: SpaceId,
    pub outcome: ProposalOutcome,
    pub inbox_path: Option<String>,
    pub target_path: Option<String>,
    pub attribution: ClaimAttribution,
    pub sources: Vec<String>,
    /// For a duplicate: the existing entry that already says this.
    pub duplicate_of: Option<String>,
    pub duplicate_reason: Option<DuplicateReason>,
    /// Existing entries the proposal contradicts.
    pub conflicts_with: Vec<String>,
    /// Existing entry the proposal adds to; a candidate for `merge`.
    pub refines: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboxItemView {
    pub path: String,
    pub target_path: Option<String>,
    pub entry_type: String,
    pub title: Option<String>,
    pub attribution: Option<ClaimAttribution>,
    pub author: Option<String>,
    pub sources: Vec<String>,
    pub stale_after: Option<NaiveDate>,
    pub due: Option<NaiveDate>,
    /// Verbatim source passages supporting an extracted proposal.
    pub quotes: Vec<String>,
    pub speaker: Option<String>,
    pub confidence: Option<f64>,
    pub extracted_by: Option<String>,
    pub conflicts_with: Vec<String>,
    pub refines: Option<String>,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListInboxResponse {
    pub space_id: SpaceId,
    pub items: Vec<InboxItemView>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    /// Promote to the target path, applying any edits.
    Accept,
    /// Archive without promoting.
    Reject,
    /// Change the proposal and keep it in the inbox.
    Edit,
    /// Fold the proposal into the existing entry at `merge_into`.
    Merge,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewInboxRequest {
    pub inbox_path: String,
    pub decision: ReviewDecision,
    #[serde(default)]
    pub destination_path: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub entry_type: Option<String>,
    #[serde(default)]
    pub stale_after: Option<NaiveDate>,
    /// Existing entry to merge into (`merge` only).
    #[serde(default)]
    pub merge_into: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewInboxResponse {
    pub space_id: SpaceId,
    pub previous_path: String,
    pub final_path: String,
    pub status: String,
    pub reviewed_by: String,
    /// Other entries the review changed (contested entries, the archived proposal).
    pub updated_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestRequest {
    /// Where the material came from, such as `telegram` or `chat-export`.
    pub source_kind: String,
    /// Locator inside that source, such as `chat-42/messages-100-180`.
    pub source_reference: String,
    #[serde(default)]
    pub format: SourceFormat,
    /// The raw text (or JSON transcript for `chat-json`).
    pub content: String,
    #[serde(default)]
    pub captured_at: Option<DateTime<Utc>>,
    /// Overrides the space's configured `owner_names` for this source.
    #[serde(default)]
    pub owner_names: Vec<String>,
    /// Extract again even if entries already cite this exact payload.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IngestResponse {
    pub space_id: SpaceId,
    #[serde(flatten)]
    pub report: IngestReport,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct CommitmentsQueryParams {
    /// Optional single space or comma-separated list of space IDs.
    #[serde(default)]
    pub spaces: Option<String>,
    /// Alias for filtering a single space (`?space=private`).
    #[serde(default)]
    pub space: Option<String>,
    #[serde(default)]
    pub include_inbox: bool,
    #[serde(default)]
    pub include_archived: bool,
    /// Also list commitments marked done.
    #[serde(default)]
    pub include_completed: bool,
    #[serde(default)]
    pub limit: Option<usize>,
}

impl CommitmentsQueryParams {
    pub fn options(&self) -> ListCommitmentsOptions {
        ListCommitmentsOptions {
            include_inbox: self.include_inbox,
            include_archived: self.include_archived,
            include_completed: self.include_completed,
            limit: self.limit,
        }
    }
}

/// Which commitments `list_commitments` returns besides open live ones.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListCommitmentsOptions {
    pub include_inbox: bool,
    pub include_archived: bool,
    pub include_completed: bool,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitmentView {
    pub space_id: SpaceId,
    pub path: String,
    pub title: Option<String>,
    pub status: String,
    pub due: Option<NaiveDate>,
    /// The date it was marked done.
    pub completed: Option<NaiveDate>,
    pub assignee: Option<String>,
    pub stale_after: Option<NaiveDate>,
    pub attribution: Option<ClaimAttribution>,
    pub sources: Vec<String>,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListCommitmentsResponse {
    pub spaces: Vec<SpaceId>,
    pub commitments: Vec<CommitmentView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompleteCommitmentRequest {
    pub path: String,
    /// Defaults to today (UTC).
    #[serde(default)]
    pub completed_on: Option<NaiveDate>,
    /// Clear the completion instead.
    #[serde(default)]
    pub reopen: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompleteCommitmentResponse {
    pub space_id: SpaceId,
    pub path: String,
    pub completed: Option<NaiveDate>,
    pub updated_by: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreferenceOrigin {
    /// Nothing stored: no reminders until the user or config sets a preference.
    Default,
    Config,
    User,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationPreferenceView {
    pub preference: NotificationPreference,
    pub source: PreferenceOrigin,
    pub updated_at: Option<DateTime<Utc>>,
    /// Channel names this server can deliver through.
    pub available_channels: Vec<String>,
}

/// Changes to the caller's reminder settings; omitted fields keep their
/// current value. Saving any change turns reminders on unless `enabled` is
/// `false`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NotificationPreferenceUpdate {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub channels: Option<Vec<String>>,
    #[serde(default)]
    pub lead_days: Option<Vec<u32>>,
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
    #[serde(default)]
    pub spaces: Option<BTreeSet<SpaceId>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RemindersQueryParams {
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListRemindersResponse {
    pub reminders: Vec<ReminderRecord>,
}

/// Who a token belongs to and what it may do, for clients that adapt their UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionView {
    pub principal: Principal,
    pub token_id: String,
    pub token_operations: BTreeSet<Operation>,
    /// Personal operations (outside any space) this token allows.
    pub personal_operations: BTreeSet<Operation>,
    /// Configured spaces the token covers and the principal is a member of.
    pub spaces: Vec<SessionSpaceView>,
    /// Whether reminders are configured on this server.
    pub reminders_available: bool,
    /// Whether this token may use the admin API.
    #[serde(default)]
    pub admin: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSpaceView {
    pub space_id: SpaceId,
    pub role: SpaceRole,
    /// Allowed by both the token scope and the role.
    pub operations: BTreeSet<Operation>,
}
