//! Typed REST client and CLI types for talking to `mnemosyne-server`.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, NaiveDate, Utc};
use mnemosyne_core::{ChangeSet, ClaimAttribution, ClarificationResponse};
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_entity: Option<bool>,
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
    pub entry_id: String,
    #[serde(default)]
    pub slug: Option<String>,
    pub entry_type: String,
    #[serde(default)]
    pub is_entity: bool,
    pub title: String,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliLinkView {
    pub target: String,
    #[serde(default)]
    pub resolved_id: Option<String>,
    #[serde(default)]
    pub target_title: Option<String>,
    pub link_kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliBacklinkView {
    pub source_id: String,
    pub source_title: String,
    pub source_type: String,
    pub link_kind: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CliEntryView {
    pub entry_id: String,
    #[serde(default)]
    pub slug: Option<String>,
    pub entry_type: String,
    pub is_entity: bool,
    pub title: String,
    pub status: String,
    pub sensitive: bool,
    pub attribution: ClaimAttribution,
    pub author: Option<String>,
    pub stale_after: Option<NaiveDate>,
    pub fields: BTreeMap<String, Value>,
    pub sources: Vec<String>,
    pub aliases: Vec<String>,
    pub body: String,
    pub outgoing_links: Vec<CliLinkView>,
    pub backlinks: Vec<CliBacklinkView>,
    #[serde(default)]
    pub merged_into: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliCreateEntryRequest {
    pub entry_type: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(default)]
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default)]
    pub sensitive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<ClaimAttribution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_after: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_from: Option<NaiveDate>,
}

/// What `DELETE /v1/entries/{entry_id}` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliDeleteEntryResponse {
    pub entry_id: String,
    pub mode: String,
    #[serde(default)]
    pub dangling_links_from: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CliEntityCandidate {
    pub entry_id: String,
    #[serde(default)]
    pub slug: Option<String>,
    pub entry_type: String,
    pub title: String,
    pub status: String,
    pub sensitive: bool,
    pub fields: BTreeMap<String, Value>,
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "resolution", rename_all = "snake_case")]
pub enum CliResolveEntityResponse {
    Exact { entity: CliEntityCandidate },
    Ambiguous { candidates: Vec<CliEntityCandidate> },
    NotFound,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliMergeEntitiesRequest {
    pub source_id: String,
    pub target_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_body: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CliMergeEntitiesResponse {
    pub source_id: String,
    pub target_id: String,
    pub target: CliEntryView,
    pub merged_aliases: Vec<String>,
    pub updated_entries: Vec<String>,
    pub links_rewritten: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CliFieldHistoryRecord {
    pub history_id: i64,
    pub entry_id: String,
    pub field_name: String,
    pub value: Value,
    pub valid_from: Option<NaiveDate>,
    pub valid_to: Option<NaiveDate>,
    pub source: Option<String>,
    pub recorded_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CliEntityHistoryResponse {
    pub entry_id: String,
    pub records: Vec<CliFieldHistoryRecord>,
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
    #[serde(default)]
    pub changeset_ids: Vec<String>,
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
    /// A deadline's date.
    #[serde(default)]
    pub due: Option<NaiveDate>,
    /// `upcoming`, `due_today`, `overdue` (a deadline), `manual`, or
    /// `scheduled` (earlier builds).
    pub kind: String,
    /// The deadline reminder a notice is about.
    #[serde(default)]
    pub deadline_id: Option<String>,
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

    pub async fn create_entry(
        &self,
        request: &CliCreateEntryRequest,
    ) -> Result<CliEntryView, CliError> {
        let endpoint = format!("{}/v1/entries", self.base_url);
        let response = self
            .http
            .post(endpoint)
            .bearer_auth(&self.bearer_token)
            .json(request)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn get_entry(&self, entry_id: &str) -> Result<CliEntryView, CliError> {
        let clean_id = entry_id.trim();
        let endpoint = format!("{}/v1/entries/{clean_id}", self.base_url);
        let response = self
            .http
            .get(endpoint)
            .bearer_auth(&self.bearer_token)
            .send()
            .await?;
        decode_json_response(response).await
    }

    /// Changes an entry's metadata, fields, aliases, status, or body.
    pub async fn update_entry(
        &self,
        entry_id: &str,
        changes: &Value,
    ) -> Result<CliEntryView, CliError> {
        let clean_id = entry_id.trim();
        let response = self
            .http
            .patch(format!("{}/v1/entries/{clean_id}", self.base_url))
            .bearer_auth(&self.bearer_token)
            .json(changes)
            .send()
            .await?;
        decode_json_response(response).await
    }

    /// Archives an entry (default) or hard-forgets it (`hard: true`).
    pub async fn delete_entry(
        &self,
        entry_id: &str,
        hard: bool,
    ) -> Result<CliDeleteEntryResponse, CliError> {
        let clean_id = entry_id.trim();
        let mut query = Vec::new();
        if hard {
            query.push(("hard", "true"));
        }
        let response = self
            .http
            .delete(format!("{}/v1/entries/{clean_id}", self.base_url))
            .bearer_auth(&self.bearer_token)
            .query(&query)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn resolve_entity(
        &self,
        query_text: &str,
        entry_type: Option<&str>,
    ) -> Result<CliResolveEntityResponse, CliError> {
        let mut query = vec![("query", query_text.to_owned())];
        if let Some(entry_type) = entry_type {
            query.push(("entry_type", entry_type.to_owned()));
        }
        let response = self
            .http
            .get(format!("{}/v1/entities/resolve", self.base_url))
            .bearer_auth(&self.bearer_token)
            .query(&query)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn merge_entities(
        &self,
        request: &CliMergeEntitiesRequest,
    ) -> Result<CliMergeEntitiesResponse, CliError> {
        let response = self
            .http
            .post(format!("{}/v1/entities/merge", self.base_url))
            .bearer_auth(&self.bearer_token)
            .json(request)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn entity_history(
        &self,
        entry_id: &str,
        field: Option<&str>,
        as_of: Option<NaiveDate>,
    ) -> Result<CliEntityHistoryResponse, CliError> {
        let clean_id = entry_id.trim();
        let mut query = Vec::new();
        if let Some(field) = field {
            query.push(("field", field.to_owned()));
        }
        if let Some(as_of) = as_of {
            query.push(("as_of", as_of.to_string()));
        }
        let response = self
            .http
            .get(format!("{}/v1/entities/{clean_id}/history", self.base_url))
            .bearer_auth(&self.bearer_token)
            .query(&query)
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
    pub async fn graph(&self, include_archived: bool) -> Result<Value, CliError> {
        let endpoint = format!("{}/v1/graph", self.base_url);
        let mut query_pairs: Vec<(&str, String)> = Vec::new();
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

    /// Sets a reminder: `{"message", "in" | "at" | "cron" | "due", "timezone"?, "link"?, "channels"?}`.
    pub async fn set_reminder(&self, request: &Value) -> Result<Value, CliError> {
        let response = self
            .http
            .post(format!("{}/v1/reminders", self.base_url))
            .bearer_auth(&self.bearer_token)
            .json(request)
            .send()
            .await?;
        decode_json_response(response).await
    }

    /// Reminders to come and open deadlines, soonest first; with `link`,
    /// only those about that entry.
    pub async fn upcoming_reminders(
        &self,
        link: Option<&str>,
        page: CliPage,
    ) -> Result<Value, CliError> {
        let mut query_pairs = Vec::new();
        if let Some(link) = link {
            query_pairs.push(("link", link.to_owned()));
        }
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

    pub async fn cancel_reminder(&self, reminder_id: &str) -> Result<Value, CliError> {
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

    /// Marks a reminder done for good: a deadline sends no more notices.
    pub async fn finish_reminder(&self, reminder_id: &str) -> Result<Value, CliError> {
        let response = self
            .http
            .post(format!(
                "{}/v1/reminders/upcoming/{reminder_id}/done",
                self.base_url
            ))
            .bearer_auth(&self.bearer_token)
            .json(&serde_json::json!({}))
            .send()
            .await?;
        decode_json_response(response).await
    }

    /// Brings a sent reminder back after `wait` (default ten minutes).
    pub async fn snooze_reminder(
        &self,
        event_id: &str,
        wait: Option<&str>,
    ) -> Result<Value, CliError> {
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

    pub async fn reminder_done(&self, event_id: &str) -> Result<Value, CliError> {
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
    pub async fn admin_overview(&self) -> Result<Value, CliError> {
        self.admin_get("/v1/admin", &[]).await
    }

    /// one change, as `{"action": "...", ...}` (see `POST /v1/admin/actions`).
    pub async fn administer(&self, action: &Value) -> Result<Value, CliError> {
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
    pub async fn provider_models(&self, provider: &str) -> Result<Value, CliError> {
        self.admin_get(&format!("/v1/admin/providers/{provider}/models"), &[])
            .await
    }

    /// configuration revisions, newest first.
    pub async fn admin_history(&self, page: CliPage) -> Result<Value, CliError> {
        let mut query = Vec::new();
        page.add_to(&mut query);
        self.admin_get("/v1/admin/history", &query).await
    }

    async fn admin_get(&self, path: &str, query: &[(&str, String)]) -> Result<Value, CliError> {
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
    async fn mcp(&self, method: &str, params: Value) -> Result<Result<Value, String>, CliError> {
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
        let reply: Value = decode_json_response(response).await?;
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
    pub async fn mcp_tools(&self) -> Result<Value, CliError> {
        match self.mcp("tools/list", serde_json::json!({})).await? {
            Ok(result) => Ok(result["tools"].clone()),
            Err(message) => Err(CliError::Config(format!("tools/list: {message}"))),
        }
    }

    /// Calls an MCP tool: its structured result, or why it failed.
    pub async fn mcp_call_tool(
        &self,
        name: &str,
        arguments: Value,
    ) -> Result<Result<Value, String>, CliError> {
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
    pub async fn transcribe(
        &self,
        file: CliFile,
        sensitive: bool,
    ) -> Result<CliTranscript, CliError> {
        let endpoint = format!("{}/v1/transcribe", self.base_url);
        let mut query_pairs = vec![("file_name", file.file_name.as_str())];
        if sensitive {
            query_pairs.push(("sensitive", "true"));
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
}

// ---------------------------------------------------------------------------
// v2 World Model API (Entities Dossier, Tables, Attachments, Capture/ChangeSets,
// Unified Triggers, Briefing, Ask/Analyze, Obsidian/JSON Export)

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliCaptureRequest {
    pub source_kind: String,
    pub source_reference: String,
    #[serde(default)]
    pub format: CliSourceFormat,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachment_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owner_names: Vec<String>,
    #[serde(default)]
    pub sensitive: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CliListChangeSetsResponse {
    pub changesets: Vec<ChangeSet>,
    #[serde(default)]
    pub page: Option<CliPageInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliAttachmentMeta {
    pub attachment_ref: String,
    pub sha256: String,
    #[serde(default)]
    pub filename: Option<String>,
    pub mime: String,
    pub extension: String,
    pub byte_length: usize,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliExportedFile {
    pub relative_path: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliObsidianExportBundle {
    pub generated_at: DateTime<Utc>,
    pub entry_count: usize,
    pub table_count: usize,
    pub files: Vec<CliExportedFile>,
}

impl MnemosyneRestClient {
    pub async fn entity_dossier(&self, entry_id: &str) -> Result<Value, CliError> {
        let clean_id = entry_id.trim();
        let response = self
            .http
            .get(format!("{}/v1/entities/{clean_id}/dossier", self.base_url))
            .bearer_auth(&self.bearer_token)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn list_tables(&self, include_archived: bool) -> Result<Value, CliError> {
        let mut query = Vec::new();
        if include_archived {
            query.push(("include_archived", "true".to_owned()));
        }
        let response = self
            .http
            .get(format!("{}/v1/tables", self.base_url))
            .bearer_auth(&self.bearer_token)
            .query(&query)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn create_table(&self, schema: &Value) -> Result<Value, CliError> {
        let response = self
            .http
            .post(format!("{}/v1/tables", self.base_url))
            .bearer_auth(&self.bearer_token)
            .json(schema)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn get_table(&self, slug: &str) -> Result<Value, CliError> {
        let response = self
            .http
            .get(format!("{}/v1/tables/{}", self.base_url, slug.trim()))
            .bearer_auth(&self.bearer_token)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn alter_table(&self, slug: &str, ops: &Value) -> Result<Value, CliError> {
        let response = self
            .http
            .patch(format!("{}/v1/tables/{}", self.base_url, slug.trim()))
            .bearer_auth(&self.bearer_token)
            .json(ops)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn archive_table(&self, slug: &str) -> Result<Value, CliError> {
        let response = self
            .http
            .delete(format!("{}/v1/tables/{}", self.base_url, slug.trim()))
            .bearer_auth(&self.bearer_token)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn insert_row(
        &self,
        slug: &str,
        cells: &Value,
        source: Option<&str>,
    ) -> Result<Value, CliError> {
        let mut body = serde_json::json!({ "cells": cells });
        if let Some(src) = source {
            body["source"] = serde_json::json!(src);
        }
        let response = self
            .http
            .post(format!("{}/v1/tables/{}/rows", self.base_url, slug.trim()))
            .bearer_auth(&self.bearer_token)
            .json(&body)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn get_row(&self, slug: &str, row_id: &str) -> Result<Value, CliError> {
        let response = self
            .http
            .get(format!(
                "{}/v1/tables/{}/rows/{}",
                self.base_url,
                slug.trim(),
                row_id.trim()
            ))
            .bearer_auth(&self.bearer_token)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn update_row(
        &self,
        slug: &str,
        row_id: &str,
        changes: &Value,
    ) -> Result<Value, CliError> {
        let response = self
            .http
            .patch(format!(
                "{}/v1/tables/{}/rows/{}",
                self.base_url,
                slug.trim(),
                row_id.trim()
            ))
            .bearer_auth(&self.bearer_token)
            .json(changes)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn archive_row(
        &self,
        slug: &str,
        row_id: &str,
        hard: bool,
        force: bool,
    ) -> Result<Value, CliError> {
        let mut query = Vec::new();
        if hard {
            query.push(("hard", "true"));
        }
        if force {
            query.push(("force", "true"));
        }
        let response = self
            .http
            .delete(format!(
                "{}/v1/tables/{}/rows/{}",
                self.base_url,
                slug.trim(),
                row_id.trim()
            ))
            .bearer_auth(&self.bearer_token)
            .query(&query)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn query_tables(&self, spec: &Value) -> Result<Value, CliError> {
        let response = self
            .http
            .post(format!("{}/v1/tables/query", self.base_url))
            .bearer_auth(&self.bearer_token)
            .json(spec)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn put_attachment(
        &self,
        bytes: Vec<u8>,
        filename: Option<&str>,
        mime: Option<&str>,
    ) -> Result<CliAttachmentMeta, CliError> {
        let mut query = Vec::new();
        if let Some(name) = filename {
            query.push(("filename", name.to_owned()));
        }
        if let Some(media) = mime {
            query.push(("mime", media.to_owned()));
        }
        let response = self
            .http
            .post(format!("{}/v1/attachments", self.base_url))
            .bearer_auth(&self.bearer_token)
            .query(&query)
            .header(
                reqwest::header::CONTENT_TYPE,
                mime.unwrap_or("application/octet-stream"),
            )
            .body(bytes)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn get_attachment(
        &self,
        sha256: &str,
    ) -> Result<(Vec<u8>, Option<String>), CliError> {
        let response = self
            .http
            .get(format!(
                "{}/v1/attachments/{}",
                self.base_url,
                sha256.trim()
            ))
            .bearer_auth(&self.bearer_token)
            .send()
            .await?;
        let status = response.status();
        if !status.is_success() {
            let status_code = status.as_u16();
            let body_bytes = response.bytes().await?;
            if let Ok(wire_error) = serde_json::from_slice::<WireErrorResponse>(&body_bytes) {
                return Err(CliError::HttpStatus {
                    status: status_code,
                    code: wire_error.code,
                    message: wire_error.error,
                });
            }
            return Err(CliError::HttpStatus {
                status: status_code,
                code: "http_error".to_owned(),
                message: String::from_utf8_lossy(&body_bytes).into_owned(),
            });
        }
        let mime = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|val| val.to_str().ok())
            .map(str::to_owned);
        let bytes = response.bytes().await?.to_vec();
        Ok((bytes, mime))
    }

    pub async fn capture(&self, request: &CliCaptureRequest) -> Result<ChangeSet, CliError> {
        let response = self
            .http
            .post(format!("{}/v1/capture", self.base_url))
            .bearer_auth(&self.bearer_token)
            .json(request)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn list_changesets(
        &self,
        status: Option<&str>,
        page: CliPage,
    ) -> Result<CliListChangeSetsResponse, CliError> {
        let mut query = Vec::new();
        if let Some(status) = status {
            query.push(("status", status.to_owned()));
        }
        page.add_to(&mut query);
        let response = self
            .http
            .get(format!("{}/v1/changesets", self.base_url))
            .bearer_auth(&self.bearer_token)
            .query(&query)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn get_changeset(&self, changeset_id: &str) -> Result<ChangeSet, CliError> {
        let response = self
            .http
            .get(format!(
                "{}/v1/changesets/{}",
                self.base_url,
                changeset_id.trim()
            ))
            .bearer_auth(&self.bearer_token)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn resolve_changeset(
        &self,
        changeset_id: &str,
        answers: &[ClarificationResponse],
    ) -> Result<ChangeSet, CliError> {
        let response = self
            .http
            .post(format!(
                "{}/v1/changesets/{}/resolve",
                self.base_url,
                changeset_id.trim()
            ))
            .bearer_auth(&self.bearer_token)
            .json(&serde_json::json!({ "answers": answers }))
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn commit_changeset(
        &self,
        changeset_id: &str,
        edited_operations: Option<&Value>,
    ) -> Result<ChangeSet, CliError> {
        let body = match edited_operations {
            Some(ops) => serde_json::json!({ "edited_operations": ops }),
            None => serde_json::json!({}),
        };
        let response = self
            .http
            .post(format!(
                "{}/v1/changesets/{}/commit",
                self.base_url,
                changeset_id.trim()
            ))
            .bearer_auth(&self.bearer_token)
            .json(&body)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn reject_changeset(
        &self,
        changeset_id: &str,
        reason: Option<&str>,
    ) -> Result<ChangeSet, CliError> {
        let body = match reason {
            Some(text) => serde_json::json!({ "reason": text }),
            None => serde_json::json!({}),
        };
        let response = self
            .http
            .post(format!(
                "{}/v1/changesets/{}/reject",
                self.base_url,
                changeset_id.trim()
            ))
            .bearer_auth(&self.bearer_token)
            .json(&body)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn revert_changeset(&self, changeset_id: &str) -> Result<ChangeSet, CliError> {
        let response = self
            .http
            .post(format!(
                "{}/v1/changesets/{}/revert",
                self.base_url,
                changeset_id.trim()
            ))
            .bearer_auth(&self.bearer_token)
            .json(&serde_json::json!({}))
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn list_triggers(
        &self,
        state: Option<&str>,
        condition_kind: Option<&str>,
        context_entity_id: Option<&str>,
        page: CliPage,
    ) -> Result<Value, CliError> {
        let mut query = Vec::new();
        if let Some(state) = state {
            query.push(("state", state.to_owned()));
        }
        if let Some(kind) = condition_kind {
            query.push(("condition_kind", kind.to_owned()));
        }
        if let Some(entity_id) = context_entity_id {
            query.push(("context_entity_id", entity_id.to_owned()));
        }
        page.add_to(&mut query);
        let response = self
            .http
            .get(format!("{}/v1/triggers", self.base_url))
            .bearer_auth(&self.bearer_token)
            .query(&query)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn create_trigger(&self, request: &Value) -> Result<Value, CliError> {
        let response = self
            .http
            .post(format!("{}/v1/triggers", self.base_url))
            .bearer_auth(&self.bearer_token)
            .json(request)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn get_trigger(&self, trigger_id: &str) -> Result<Value, CliError> {
        let response = self
            .http
            .get(format!(
                "{}/v1/triggers/{}",
                self.base_url,
                trigger_id.trim()
            ))
            .bearer_auth(&self.bearer_token)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn done_trigger(&self, trigger_id: &str) -> Result<Value, CliError> {
        let response = self
            .http
            .post(format!(
                "{}/v1/triggers/{}/done",
                self.base_url,
                trigger_id.trim()
            ))
            .bearer_auth(&self.bearer_token)
            .json(&serde_json::json!({}))
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn snooze_trigger(
        &self,
        trigger_id: &str,
        wait: Option<&str>,
        until: Option<&str>,
    ) -> Result<Value, CliError> {
        let body = match (wait, until) {
            (Some(w), None) => serde_json::json!({ "in": w }),
            (None, Some(u)) => serde_json::json!({ "until": u }),
            (Some(_), Some(_)) => {
                return Err(CliError::Config(
                    "specify either `in` or `until`, not both".to_owned(),
                ));
            }
            (None, None) => serde_json::json!({}),
        };
        let response = self
            .http
            .post(format!(
                "{}/v1/triggers/{}/snooze",
                self.base_url,
                trigger_id.trim()
            ))
            .bearer_auth(&self.bearer_token)
            .json(&body)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn dismiss_trigger(&self, trigger_id: &str) -> Result<Value, CliError> {
        let response = self
            .http
            .post(format!(
                "{}/v1/triggers/{}/dismiss",
                self.base_url,
                trigger_id.trim()
            ))
            .bearer_auth(&self.bearer_token)
            .json(&serde_json::json!({}))
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn get_briefing(
        &self,
        scope: Option<&str>,
        entity_id: Option<&str>,
    ) -> Result<Value, CliError> {
        let mut query = Vec::new();
        if let Some(scope) = scope {
            query.push(("scope", scope.to_owned()));
        }
        if let Some(entity_id) = entity_id {
            query.push(("entity_id", entity_id.to_owned()));
        }
        let response = self
            .http
            .get(format!("{}/v1/briefing", self.base_url))
            .bearer_auth(&self.bearer_token)
            .query(&query)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn ask(&self, request: &Value) -> Result<Value, CliError> {
        let response = self
            .http
            .post(format!("{}/v1/ask", self.base_url))
            .bearer_auth(&self.bearer_token)
            .json(request)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn analyze(&self, request: &Value) -> Result<Value, CliError> {
        let response = self
            .http
            .post(format!("{}/v1/analyze", self.base_url))
            .bearer_auth(&self.bearer_token)
            .json(request)
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn export_obsidian(
        &self,
        include_archived: bool,
    ) -> Result<CliObsidianExportBundle, CliError> {
        let response = self
            .http
            .post(format!("{}/v1/export/obsidian", self.base_url))
            .bearer_auth(&self.bearer_token)
            .json(&serde_json::json!({ "include_archived": include_archived }))
            .send()
            .await?;
        decode_json_response(response).await
    }

    pub async fn export_json(&self, include_archived: bool) -> Result<Value, CliError> {
        let response = self
            .http
            .post(format!("{}/v1/export/json", self.base_url))
            .bearer_auth(&self.bearer_token)
            .json(&serde_json::json!({ "include_archived": include_archived }))
            .send()
            .await?;
        decode_json_response(response).await
    }
}

/// Validates and writes an [`CliObsidianExportBundle`] strictly inside `output_dir`,
/// refusing any traversal (`..`), absolute paths, or Windows separators.
pub fn write_obsidian_bundle(
    output_dir: &Path,
    bundle: &CliObsidianExportBundle,
) -> Result<Vec<PathBuf>, CliError> {
    std::fs::create_dir_all(output_dir).map_err(|error| {
        CliError::Config(format!(
            "cannot create export directory `{}`: {error}",
            output_dir.display()
        ))
    })?;
    let canonical_root = std::fs::canonicalize(output_dir).map_err(|error| {
        CliError::Config(format!(
            "cannot resolve export directory `{}`: {error}",
            output_dir.display()
        ))
    })?;

    let mut written = Vec::with_capacity(bundle.files.len());
    for file in &bundle.files {
        let rel = safe_bundle_relative_path(&file.relative_path)?;
        let destination = canonical_root.join(&rel);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                CliError::Config(format!(
                    "cannot create directory `{}`: {error}",
                    parent.display()
                ))
            })?;
            let canonical_parent = std::fs::canonicalize(parent).map_err(|error| {
                CliError::Config(format!(
                    "cannot resolve parent `{}`: {error}",
                    parent.display()
                ))
            })?;
            if !canonical_parent.starts_with(&canonical_root) {
                return Err(CliError::Config(format!(
                    "refused export path escaping `{}`: `{}`",
                    canonical_root.display(),
                    file.relative_path
                )));
            }
        }
        std::fs::write(&destination, &file.content).map_err(|error| {
            CliError::Config(format!("cannot write `{}`: {error}", destination.display()))
        })?;
        written.push(destination);
    }
    Ok(written)
}

fn safe_bundle_relative_path(raw: &str) -> Result<PathBuf, CliError> {
    if raw.is_empty() || raw.starts_with('/') || raw.contains('\\') || raw.contains('\0') {
        return Err(CliError::Config(format!(
            "unsafe relative path in export bundle: `{raw}`"
        )));
    }
    let mut clean = PathBuf::new();
    for segment in raw.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(CliError::Config(format!(
                "unsafe relative path in export bundle: `{raw}`"
            )));
        }
        let path = Path::new(segment);
        let mut components = path.components();
        match (components.next(), components.next()) {
            (Some(Component::Normal(part)), None) => clean.push(part),
            _ => {
                return Err(CliError::Config(format!(
                    "unsafe relative path in export bundle: `{raw}`"
                )));
            }
        }
    }
    Ok(clean)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_obsidian_bundle_writes_valid_files_and_rejects_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let good = CliObsidianExportBundle {
            generated_at: Utc::now(),
            entry_count: 1,
            table_count: 1,
            files: vec![
                CliExportedFile {
                    relative_path: "entries/people/aram.md".to_owned(),
                    content: "---\ntype: person\n---\nHello\n".to_owned(),
                },
                CliExportedFile {
                    relative_path: "tables/payments.csv".to_owned(),
                    content: "id\r\n1\r\n".to_owned(),
                },
            ],
        };
        let written = write_obsidian_bundle(dir.path(), &good).unwrap();
        assert_eq!(written.len(), 2);
        assert!(dir.path().join("entries/people/aram.md").is_file());
        assert!(dir.path().join("tables/payments.csv").is_file());

        for bad_path in [
            "../escape.md",
            "/etc/passwd",
            "entries/../../escape.md",
            "entries\\escape.md",
            "",
        ] {
            let bad = CliObsidianExportBundle {
                generated_at: Utc::now(),
                entry_count: 1,
                table_count: 0,
                files: vec![CliExportedFile {
                    relative_path: bad_path.to_owned(),
                    content: "bad".to_owned(),
                }],
            };
            assert!(
                write_obsidian_bundle(dir.path(), &bad).is_err(),
                "must reject `{bad_path}`"
            );
        }
    }
}
