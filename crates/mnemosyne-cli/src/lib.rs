//! Typed REST client and CLI types for talking to `mnemosyne-server`.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, Utc};
use mnemosyne_core::ClaimAttribution;
use reqwest::{Client, Response};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

#[derive(Debug, thiserror::Error)]
pub enum CliError {
    #[error("server returned HTTP {status} ({code}): {message}")]
    HttpStatus {
        status: u16,
        code: String,
        message: String,
    },

    #[error("HTTP transport error: {0}")]
    Transport(#[from] reqwest::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("CLI configuration error: {0}")]
    Config(String),
}

impl CliError {
    pub fn http_status(&self) -> Option<u16> {
        match self {
            Self::HttpStatus { status, .. } => Some(*status),
            _ => None,
        }
    }
}

#[derive(Debug, Deserialize)]
struct WireErrorResponse {
    code: String,
    error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliSearchRequest {
    pub query: String,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CliSearchHit {
    pub path: String,
    pub entry_type: String,
    pub title: Option<String>,
    pub status: String,
    pub stale_after: Option<NaiveDate>,
    pub snippet: String,
    pub score: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CliSearchResponse {
    pub hits: Vec<CliSearchHit>,
    #[serde(default)]
    pub page: Option<CliPageInfo>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CliEntryView {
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
pub struct CliWriteInboxRequest {
    pub entry_type: String,
    pub title: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<ClaimAttribution>,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_after: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliProposalOutcome {
    Proposed,
    Duplicate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliWriteInboxResponse {
    pub outcome: CliProposalOutcome,
    pub inbox_path: Option<String>,
    pub target_path: Option<String>,
    pub attribution: ClaimAttribution,
    pub sources: Vec<String>,
    #[serde(default)]
    pub duplicate_of: Option<String>,
    #[serde(default)]
    pub duplicate_reason: Option<String>,
    #[serde(default)]
    pub conflicts_with: Vec<String>,
    #[serde(default)]
    pub refines: Option<String>,
    /// The conflict judge looks at it shortly; the inbox shows what it finds.
    #[serde(default)]
    pub conflict_check_pending: bool,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CliInboxItem {
    pub path: String,
    pub target_path: Option<String>,
    pub entry_type: String,
    pub title: Option<String>,
    pub attribution: Option<ClaimAttribution>,
    pub author: Option<String>,
    pub sources: Vec<String>,
    pub stale_after: Option<NaiveDate>,
    #[serde(default)]
    pub due: Option<NaiveDate>,
    #[serde(default)]
    pub quotes: Vec<String>,
    #[serde(default)]
    pub speaker: Option<String>,
    #[serde(default)]
    pub confidence: Option<f64>,
    #[serde(default)]
    pub extracted_by: Option<String>,
    #[serde(default)]
    pub conflicts_with: Vec<String>,
    #[serde(default)]
    pub refines: Option<String>,
    #[serde(default)]
    pub conflict_check_pending: bool,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CliListInboxResponse {
    pub items: Vec<CliInboxItem>,
    #[serde(default)]
    pub page: Option<CliPageInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliReviewDecision {
    Accept,
    Reject,
    Edit,
    Merge,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliReviewInboxRequest {
    pub inbox_path: String,
    pub decision: CliReviewDecision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_after: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_into: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliReviewInboxResponse {
    pub previous_path: String,
    pub final_path: String,
    pub status: String,
    pub reviewed_by: String,
    #[serde(default)]
    pub updated_paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliMergeDraftRequest {
    pub inbox_path: String,
    pub merge_into: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliMergeDraftResponse {
    pub inbox_path: String,
    pub merge_into: String,
    pub body: String,
    pub drafted_by: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum CliSourceFormat {
    #[default]
    Text,
    Markdown,
    ChatJson,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliIngestRequest {
    pub source_kind: String,
    pub source_reference: String,
    pub format: CliSourceFormat,
    pub content: String,
    #[serde(default)]
    pub captured_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub owner_names: Vec<String>,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliProposedEntry {
    pub inbox_path: String,
    pub target_path: String,
    pub entry_type: String,
    pub title: String,
    pub attribution: ClaimAttribution,
    #[serde(default)]
    pub conflicts_with: Vec<String>,
    #[serde(default)]
    pub refines: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CliDuplicateEntry {
    pub entry_type: String,
    pub title: String,
    pub existing_path: String,
    pub reason: String,
    #[serde(default)]
    pub similarity: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliRejectedItem {
    pub part: usize,
    pub title: Option<String>,
    pub reason: String,
    #[serde(default)]
    pub raw_output: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CliIngestReport {
    pub raw_content_id: String,
    pub raw_already_archived: bool,
    pub already_ingested: bool,
    pub parts: usize,
    pub extracted_by: Option<String>,
    pub proposed: Vec<CliProposedEntry>,
    pub duplicates: Vec<CliDuplicateEntry>,
    pub rejected: Vec<CliRejectedItem>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub commits: Vec<String>,
    /// How many parts were read when the job was stopped early.
    #[serde(default)]
    pub stopped_after: Option<usize>,
}

/// A source queued for extraction, and how far it got.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CliIngestJob {
    pub job_id: String,
    /// `queued`, `running`, `done`, `failed` or `cancelled`.
    pub state: String,
    pub source_kind: String,
    pub source_reference: String,
    pub parts_done: usize,
    pub parts_total: usize,
    #[serde(default)]
    pub cancel_requested: bool,
    pub report: Option<CliIngestReport>,
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
}

impl CliIngestJob {
    pub fn is_finished(&self) -> bool {
        matches!(self.state.as_str(), "done" | "failed" | "cancelled")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CliIngestJobs {
    pub jobs: Vec<CliIngestJob>,
    #[serde(default)]
    pub page: Option<CliPageInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliCommitmentView {
    pub path: String,
    pub title: Option<String>,
    pub status: String,
    pub due: Option<NaiveDate>,
    #[serde(default)]
    pub completed: Option<NaiveDate>,
    pub stale_after: Option<NaiveDate>,
    pub attribution: Option<ClaimAttribution>,
    pub sources: Vec<String>,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliListCommitmentsResponse {
    pub commitments: Vec<CliCommitmentView>,
    #[serde(default)]
    pub page: Option<CliPageInfo>,
}

/// Which page of a list to ask for; the server's defaults when empty.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CliPage {
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

impl CliPage {
    fn add_to(self, query: &mut Vec<(&'static str, String)>) {
        if let Some(limit) = self.limit {
            query.push(("limit", limit.to_string()));
        }
        if let Some(offset) = self.offset {
            query.push(("offset", offset.to_string()));
        }
    }
}

/// Which page an answer holds, and where the next one starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliPageInfo {
    pub offset: usize,
    pub limit: usize,
    pub next_offset: Option<usize>,
}

/// Which commitments to list besides open live ones.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CliCommitmentsFilter {
    pub include_inbox: bool,
    pub include_archived: bool,
    pub include_completed: bool,
    pub page: CliPage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliCompleteCommitmentRequest {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_on: Option<NaiveDate>,
    #[serde(default)]
    pub reopen: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliCompleteCommitmentResponse {
    pub path: String,
    pub completed: Option<NaiveDate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliNotificationPreference {
    pub enabled: bool,
    pub channels: Vec<String>,
    pub lead_days: Vec<u32>,
    pub remind_on_due_date: bool,
    pub overdue_repeat_days: u32,
    pub overdue_horizon_days: u32,
    /// `HH:MM` in `timezone`.
    pub deliver_at: String,
    pub timezone: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliNotificationPreferenceView {
    pub preference: CliNotificationPreference,
    /// `default` (nothing stored, reminders off), `config`, or `owner`.
    pub source: String,
    pub updated_at: Option<DateTime<Utc>>,
    pub available_channels: Vec<String>,
}

/// What the server offers; answering at all means the token is right.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliSessionView {
    pub reminders_available: bool,
    /// The entry types the server offers, as the admin API describes them.
    #[serde(default)]
    pub entry_types: Vec<Value>,
}

/// Changes to reminder settings; `None` keeps the current value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliNotificationPreferenceUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channels: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_days: Option<Vec<u32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remind_on_due_date: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overdue_repeat_days: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overdue_horizon_days: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliver_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliDeliveryStatus {
    pub channel: String,
    /// `pending`, `delivered`, `failed` (will retry) or `abandoned`.
    pub state: String,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliReminder {
    pub event_id: String,
    /// The entry it is about, when it is about one.
    #[serde(default)]
    pub entry_path: Option<String>,
    pub title: String,
    /// A commitment's due date.
    #[serde(default)]
    pub due: Option<NaiveDate>,
    /// `upcoming`, `due_today`, `overdue`, `scheduled` or `manual`.
    pub kind: String,
    #[serde(default)]
    pub done_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub days_until_due: Option<i64>,
    #[serde(default)]
    pub days_overdue: Option<i64>,
    pub slot: String,
    pub scheduled_for: NaiveDate,
    pub created_at: DateTime<Utc>,
    pub deliveries: Vec<CliDeliveryStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliListRemindersResponse {
    pub reminders: Vec<CliReminder>,
    #[serde(default)]
    pub page: Option<CliPageInfo>,
}

#[derive(Debug, Clone)]
pub struct MnemosyneRestClient {
    http: Client,
    base_url: String,
    bearer_token: String,
}

impl MnemosyneRestClient {
    pub fn new(
        base_url: impl Into<String>,
        bearer_token: impl Into<String>,
    ) -> Result<Self, CliError> {
        let normalized_url = base_url.into().trim_end_matches('/').to_owned();
        if normalized_url.is_empty() {
            return Err(CliError::Config("server URL cannot be empty".to_owned()));
        }
        let token = bearer_token.into().trim().to_owned();
        if token.is_empty() {
            return Err(CliError::Config(
                "bearer token is required (pass --token, --token-file, or MNEMOSYNE_TOKEN)"
                    .to_owned(),
            ));
        }
        Ok(Self {
            http: Client::new(),
            base_url: normalized_url,
            bearer_token: token,
        })
    }

    pub async fn search(&self, request: &CliSearchRequest) -> Result<CliSearchResponse, CliError> {
        let endpoint = format!("{}/v1/search", self.base_url);
        let response = self
            .http
            .post(endpoint)
            .bearer_auth(&self.bearer_token)
            .json(request)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn read_entry(&self, path: &str) -> Result<CliEntryView, CliError> {
        let clean_path = path.trim_start_matches('/');
        let endpoint = format!("{}/v1/entries/{clean_path}", self.base_url);
        let response = self
            .http
            .get(endpoint)
            .bearer_auth(&self.bearer_token)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn write_inbox(
        &self,
        request: &CliWriteInboxRequest,
    ) -> Result<CliWriteInboxResponse, CliError> {
        let endpoint = format!("{}/v1/inbox", self.base_url);
        let response = self
            .http
            .post(endpoint)
            .bearer_auth(&self.bearer_token)
            .json(request)
            .send()
            .await?;
        decode_json_response(response).await
    }

    /// Queues a source for extraction; returns the job at once.
    pub async fn ingest(&self, request: &CliIngestRequest) -> Result<CliIngestJob, CliError> {
        let endpoint = format!("{}/v1/ingest", self.base_url);
        let response = self
            .http
            .post(endpoint)
            .bearer_auth(&self.bearer_token)
            .json(request)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn list_inbox(&self, page: CliPage) -> Result<CliListInboxResponse, CliError> {
        let endpoint = format!("{}/v1/inbox", self.base_url);
        let mut query_pairs = Vec::new();
        page.add_to(&mut query_pairs);
        let response = self
            .http
            .get(endpoint)
            .bearer_auth(&self.bearer_token)
            .query(&query_pairs)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn review_inbox(
        &self,
        request: &CliReviewInboxRequest,
    ) -> Result<CliReviewInboxResponse, CliError> {
        let endpoint = format!("{}/v1/inbox/review", self.base_url);
        let response = self
            .http
            .post(endpoint)
            .bearer_auth(&self.bearer_token)
            .json(request)
            .send()
            .await?;
        decode_json_response(response).await
    }

    /// Asks the chat model for a merged body; changes nothing.
    pub async fn draft_merge(
        &self,
        request: &CliMergeDraftRequest,
    ) -> Result<CliMergeDraftResponse, CliError> {
        let endpoint = format!("{}/v1/inbox/merge-draft", self.base_url);
        let response = self
            .http
            .post(endpoint)
            .bearer_auth(&self.bearer_token)
            .json(request)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn list_commitments(
        &self,
        filter: CliCommitmentsFilter,
    ) -> Result<CliListCommitmentsResponse, CliError> {
        let endpoint = format!("{}/v1/commitments", self.base_url);
        let mut query_pairs: Vec<(&str, String)> = Vec::new();
        if filter.include_inbox {
            query_pairs.push(("include_inbox", "true".to_owned()));
        }
        if filter.include_archived {
            query_pairs.push(("include_archived", "true".to_owned()));
        }
        if filter.include_completed {
            query_pairs.push(("include_completed", "true".to_owned()));
        }
        filter.page.add_to(&mut query_pairs);

        let response = self
            .http
            .get(endpoint)
            .bearer_auth(&self.bearer_token)
            .query(&query_pairs)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn complete_commitment(
        &self,
        request: &CliCompleteCommitmentRequest,
    ) -> Result<CliCompleteCommitmentResponse, CliError> {
        let endpoint = format!("{}/v1/commitments/complete", self.base_url);
        let response = self
            .http
            .post(endpoint)
            .bearer_auth(&self.bearer_token)
            .json(request)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn session(&self) -> Result<CliSessionView, CliError> {
        let endpoint = format!("{}/v1/session", self.base_url);
        let response = self
            .http
            .get(endpoint)
            .bearer_auth(&self.bearer_token)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn notification_preferences(
        &self,
    ) -> Result<CliNotificationPreferenceView, CliError> {
        let endpoint = format!("{}/v1/notifications/preferences", self.base_url);
        let response = self
            .http
            .get(endpoint)
            .bearer_auth(&self.bearer_token)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn update_notification_preferences(
        &self,
        update: &CliNotificationPreferenceUpdate,
    ) -> Result<CliNotificationPreferenceView, CliError> {
        let endpoint = format!("{}/v1/notifications/preferences", self.base_url);
        let response = self
            .http
            .put(endpoint)
            .bearer_auth(&self.bearer_token)
            .json(update)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn list_reminders(
        &self,
        page: CliPage,
    ) -> Result<CliListRemindersResponse, CliError> {
        let endpoint = format!("{}/v1/reminders", self.base_url);
        let mut query_pairs = Vec::new();
        page.add_to(&mut query_pairs);
        let response = self
            .http
            .get(endpoint)
            .bearer_auth(&self.bearer_token)
            .query(&query_pairs)
            .send()
            .await?;
        decode_json_response(response).await
    }

    /// The knowledge graph: entries and the wikilinks between them.
    pub async fn graph(
        &self,
        include_inbox: bool,
        include_archived: bool,
    ) -> Result<serde_json::Value, CliError> {
        let endpoint = format!("{}/v1/graph", self.base_url);
        let mut query_pairs: Vec<(&str, String)> = Vec::new();
        if include_inbox {
            query_pairs.push(("include_inbox", "true".to_owned()));
        }
        if include_archived {
            query_pairs.push(("include_archived", "true".to_owned()));
        }
        let response = self
            .http
            .get(endpoint)
            .bearer_auth(&self.bearer_token)
            .query(&query_pairs)
            .send()
            .await?;
        decode_json_response(response).await
    }

    /// Sets a reminder: `{"message", "in" | "at" | "cron", "timezone"?, "link"?, "channels"?}`.
    pub async fn set_reminder(
        &self,
        request: &serde_json::Value,
    ) -> Result<serde_json::Value, CliError> {
        let response = self
            .http
            .post(format!("{}/v1/reminders", self.base_url))
            .bearer_auth(&self.bearer_token)
            .json(request)
            .send()
            .await?;
        decode_json_response(response).await
    }

    /// Set reminders waiting to fire and entries' schedules, soonest first.
    pub async fn upcoming_reminders(&self, page: CliPage) -> Result<serde_json::Value, CliError> {
        let mut query_pairs = Vec::new();
        page.add_to(&mut query_pairs);
        let response = self
            .http
            .get(format!("{}/v1/reminders/upcoming", self.base_url))
            .bearer_auth(&self.bearer_token)
            .query(&query_pairs)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn cancel_reminder(&self, reminder_id: &str) -> Result<serde_json::Value, CliError> {
        let response = self
            .http
            .delete(format!(
                "{}/v1/reminders/upcoming/{reminder_id}",
                self.base_url
            ))
            .bearer_auth(&self.bearer_token)
            .send()
            .await?;
        decode_json_response(response).await
    }

    /// Brings a sent reminder back after `wait` (default ten minutes).
    pub async fn snooze_reminder(
        &self,
        event_id: &str,
        wait: Option<&str>,
    ) -> Result<serde_json::Value, CliError> {
        let body = match wait {
            Some(wait) => serde_json::json!({ "in": wait }),
            None => serde_json::json!({}),
        };
        let response = self
            .http
            .post(format!("{}/v1/reminders/{event_id}/snooze", self.base_url))
            .bearer_auth(&self.bearer_token)
            .json(&body)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn reminder_done(&self, event_id: &str) -> Result<serde_json::Value, CliError> {
        let response = self
            .http
            .post(format!("{}/v1/reminders/{event_id}/done", self.base_url))
            .bearer_auth(&self.bearer_token)
            .json(&serde_json::json!({}))
            .send()
            .await?;
        decode_json_response(response).await
    }

    /// Ingest jobs, newest first.
    pub async fn ingest_jobs(&self, page: CliPage) -> Result<CliIngestJobs, CliError> {
        let mut query_pairs = Vec::new();
        page.add_to(&mut query_pairs);
        let response = self
            .http
            .get(format!("{}/v1/ingest/jobs", self.base_url))
            .bearer_auth(&self.bearer_token)
            .query(&query_pairs)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn ingest_job(&self, job_id: &str) -> Result<CliIngestJob, CliError> {
        let response = self
            .http
            .get(format!("{}/v1/ingest/jobs/{job_id}", self.base_url))
            .bearer_auth(&self.bearer_token)
            .send()
            .await?;
        decode_json_response(response).await
    }

    /// Cancels a queued job, or stops a running one after its current part.
    pub async fn cancel_ingest_job(&self, job_id: &str) -> Result<CliIngestJob, CliError> {
        let response = self
            .http
            .delete(format!("{}/v1/ingest/jobs/{job_id}", self.base_url))
            .bearer_auth(&self.bearer_token)
            .send()
            .await?;
        decode_json_response(response).await
    }

    /// The configuration in force.
    pub async fn admin_overview(&self) -> Result<serde_json::Value, CliError> {
        self.admin_get("/v1/admin", &[]).await
    }

    /// one change, as `{"action": "...", ...}` (see `POST /v1/admin/actions`).
    pub async fn administer(
        &self,
        action: &serde_json::Value,
    ) -> Result<serde_json::Value, CliError> {
        let endpoint = format!("{}/v1/admin/actions", self.base_url);
        let response = self
            .http
            .post(endpoint)
            .bearer_auth(&self.bearer_token)
            .json(action)
            .send()
            .await?;
        decode_json_response(response).await
    }

    /// the models a configured provider offers.
    pub async fn provider_models(&self, provider: &str) -> Result<serde_json::Value, CliError> {
        self.admin_get(&format!("/v1/admin/providers/{provider}/models"), &[])
            .await
    }

    /// configuration revisions, newest first.
    pub async fn admin_history(&self, page: CliPage) -> Result<serde_json::Value, CliError> {
        let mut query = Vec::new();
        page.add_to(&mut query);
        self.admin_get("/v1/admin/history", &query).await
    }

    async fn admin_get(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<serde_json::Value, CliError> {
        let response = self
            .http
            .get(format!("{}{path}", self.base_url))
            .bearer_auth(&self.bearer_token)
            .query(query)
            .send()
            .await?;
        decode_json_response(response).await
    }
}

async fn decode_json_response<T: DeserializeOwned>(response: Response) -> Result<T, CliError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response.json::<T>().await?);
    }

    let status_code = status.as_u16();
    let body_bytes = response.bytes().await?;
    if let Ok(wire_error) = serde_json::from_slice::<WireErrorResponse>(&body_bytes) {
        Err(CliError::HttpStatus {
            status: status_code,
            code: wire_error.code,
            message: wire_error.error,
        })
    } else {
        let fallback_text = String::from_utf8_lossy(&body_bytes).into_owned();
        Err(CliError::HttpStatus {
            status: status_code,
            code: "http_error".to_owned(),
            message: fallback_text,
        })
    }
}

/// What `PATCH /v1/entries/{path}` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliUpdateEntryResponse {
    pub previous_path: String,
    pub path: String,
    pub status: String,
    #[serde(default)]
    pub relinked: Vec<String>,
    #[serde(default)]
    pub reminders_moved: usize,
}

/// What `DELETE /v1/entries/{path}` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliDeleteEntryResponse {
    pub path: String,
    #[serde(default)]
    pub dangling_links_from: Vec<String>,
}

impl MnemosyneRestClient {
    /// Changes an entry's fields, status or path. `changes` is the request
    /// body: fields left out stay, `null` removes an optional one.
    pub async fn update_entry(
        &self,
        path: &str,
        changes: &serde_json::Value,
    ) -> Result<CliUpdateEntryResponse, CliError> {
        let clean_path = path.trim_start_matches('/');
        let response = self
            .http
            .patch(format!("{}/v1/entries/{clean_path}", self.base_url))
            .bearer_auth(&self.bearer_token)
            .json(changes)
            .send()
            .await?;
        decode_json_response(response).await
    }

    /// Deletes an entry (git history keeps it).
    pub async fn delete_entry(&self, path: &str) -> Result<CliDeleteEntryResponse, CliError> {
        let clean_path = path.trim_start_matches('/');
        let response = self
            .http
            .delete(format!("{}/v1/entries/{clean_path}", self.base_url))
            .bearer_auth(&self.bearer_token)
            .send()
            .await?;
        decode_json_response(response).await
    }
}

/// One turn of a conversation with the assistant: `user` (the owner) or `assistant`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliConverseTurn {
    pub role: String,
    pub text: String,
}

impl CliConverseTurn {
    pub fn owner(text: impl Into<String>) -> Self {
        Self {
            role: "user".to_owned(),
            text: text.into(),
        }
    }

    pub fn assistant(text: impl Into<String>) -> Self {
        Self {
            role: "assistant".to_owned(),
            text: text.into(),
        }
    }
}

/// A tool the assistant used while answering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliAgentAction {
    pub tool: String,
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
}

/// What `POST /v1/converse` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliConverseResponse {
    pub reply: String,
    #[serde(default)]
    pub actions: Vec<CliAgentAction>,
}

impl MnemosyneRestClient {
    /// The assistant's answer to the conversation so far (oldest turn
    /// first, the owner's last). It may take a while: the model may use
    /// several tools before it answers.
    pub async fn converse(
        &self,
        messages: &[CliConverseTurn],
    ) -> Result<CliConverseResponse, CliError> {
        let endpoint = format!("{}/v1/converse", self.base_url);
        let response = self
            .http
            .post(endpoint)
            .bearer_auth(&self.bearer_token)
            .json(&serde_json::json!({ "messages": messages }))
            .send()
            .await?;
        decode_json_response(response).await
    }
}

impl MnemosyneRestClient {
    /// One JSON-RPC call to the MCP endpoint: its `result`, or the error
    /// it answered with as `Ok(Err(message))`.
    async fn mcp(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<Result<serde_json::Value, String>, CliError> {
        let endpoint = format!("{}/mcp", self.base_url);
        let response = self
            .http
            .post(endpoint)
            .bearer_auth(&self.bearer_token)
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": method,
                "params": params,
            }))
            .send()
            .await?;
        let reply: serde_json::Value = decode_json_response(response).await?;
        if let Some(error) = reply.get("error") {
            let message = error["message"]
                .as_str()
                .unwrap_or("the tool failed")
                .to_owned();
            return Ok(Err(message));
        }
        Ok(Ok(reply["result"].clone()))
    }

    /// The MCP tool definitions (`tools/list`).
    pub async fn mcp_tools(&self) -> Result<serde_json::Value, CliError> {
        match self.mcp("tools/list", serde_json::json!({})).await? {
            Ok(result) => Ok(result["tools"].clone()),
            Err(message) => Err(CliError::Config(format!("tools/list: {message}"))),
        }
    }

    /// Calls an MCP tool: its structured result, or why it failed.
    pub async fn mcp_call_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<Result<serde_json::Value, String>, CliError> {
        Ok(self
            .mcp(
                "tools/call",
                serde_json::json!({ "name": name, "arguments": arguments }),
            )
            .await?
            .map(|result| result["structuredContent"].clone()))
    }
}

/// What `POST /v1/ingest/file` answers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliIngestFileResponse {
    pub file_name: String,
    /// `text`, `markdown`, `chat_json`, `pdf`, `docx` or `audio`.
    pub read_as: String,
    #[serde(default)]
    pub transcript: Option<String>,
    #[serde(default)]
    pub transcribed_by: Option<String>,
    pub job: CliIngestJob,
}

/// What `POST /v1/transcribe` answers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliTranscript {
    pub text: String,
    pub transcribed_by: String,
}

/// A file to send, and where it came from.
#[derive(Debug, Clone, Default)]
pub struct CliFile {
    pub file_name: String,
    pub media_type: Option<String>,
    pub bytes: Vec<u8>,
}

impl MnemosyneRestClient {
    /// Sends any file for the server to read (or transcribe) and ingest.
    pub async fn ingest_file(
        &self,
        file: CliFile,
        source_kind: Option<&str>,
        source_reference: Option<&str>,
        force: bool,
    ) -> Result<CliIngestFileResponse, CliError> {
        let endpoint = format!("{}/v1/ingest/file", self.base_url);
        let mut query_pairs = vec![("file_name", file.file_name.clone())];
        if let Some(kind) = source_kind {
            query_pairs.push(("source_kind", kind.to_owned()));
        }
        if let Some(reference) = source_reference {
            query_pairs.push(("source_reference", reference.to_owned()));
        }
        if force {
            query_pairs.push(("force", "true".to_owned()));
        }
        let response = self
            .http
            .post(endpoint)
            .bearer_auth(&self.bearer_token)
            .query(&query_pairs)
            .header(
                reqwest::header::CONTENT_TYPE,
                file.media_type
                    .as_deref()
                    .unwrap_or("application/octet-stream"),
            )
            .body(file.bytes)
            .send()
            .await?;
        decode_json_response(response).await
    }

    /// What is said in an audio file.
    pub async fn transcribe(&self, file: CliFile) -> Result<CliTranscript, CliError> {
        let endpoint = format!("{}/v1/transcribe", self.base_url);
        let response = self
            .http
            .post(endpoint)
            .bearer_auth(&self.bearer_token)
            .query(&[("file_name", file.file_name.as_str())])
            .header(
                reqwest::header::CONTENT_TYPE,
                file.media_type
                    .as_deref()
                    .unwrap_or("application/octet-stream"),
            )
            .body(file.bytes)
            .send()
            .await?;
        decode_json_response(response).await
    }
}
