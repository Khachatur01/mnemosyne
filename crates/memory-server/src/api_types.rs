use std::collections::BTreeMap;

use chrono::NaiveDate;
use memory_core::{ClaimAttribution, SpaceId};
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteInboxResponse {
    pub space_id: SpaceId,
    pub inbox_path: String,
    pub target_path: String,
    pub status: String,
    pub attribution: ClaimAttribution,
    pub sources: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxItemView {
    pub path: String,
    pub target_path: Option<String>,
    pub entry_type: String,
    pub title: Option<String>,
    pub attribution: Option<ClaimAttribution>,
    pub author: Option<String>,
    pub sources: Vec<String>,
    pub stale_after: Option<NaiveDate>,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListInboxResponse {
    pub space_id: SpaceId,
    pub items: Vec<InboxItemView>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    Accept,
    Reject,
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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewInboxResponse {
    pub space_id: SpaceId,
    pub previous_path: String,
    pub final_path: String,
    pub status: String,
    pub reviewed_by: String,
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
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitmentView {
    pub space_id: SpaceId,
    pub path: String,
    pub title: Option<String>,
    pub status: String,
    pub due: Option<NaiveDate>,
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
