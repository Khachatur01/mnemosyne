use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{FromRequest, FromRequestParts, Path, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use mnemosyne_core::ProviderName;
use mnemosyne_store::EntryPath;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::admin::{
    AdminAction, AdminOutcome, AdminOverview, HistoryPage, HistoryQueryParams, ProviderModels,
};
use crate::api_types::{
    CommitmentsQueryParams, CompleteCommitmentRequest, CompleteCommitmentResponse, ConverseRequest,
    ConverseResponse, DeleteEntryResponse, EntryView, IngestJobView, IngestJobsQuery,
    IngestJobsResponse, IngestRequest, ListCommitmentsResponse, ListInboxResponse,
    ListRemindersResponse, MergeDraftRequest, MergeDraftResponse, NotificationPreferenceUpdate,
    NotificationPreferenceView, PageQuery, ProposalOutcome, RemindersQueryParams,
    ReviewInboxRequest, ReviewInboxResponse, SearchRequest, SearchResponse, SessionView,
    SetReminderRequest, SetReminderView, SnoozeRequest, UpcomingRemindersResponse,
    UpdateEntryRequest, UpdateEntryResponse, WriteInboxRequest, WriteInboxResponse,
};
use crate::error::ServerError;
use crate::graph::{GraphOptions, GraphView};
use crate::service::MnemosyneService;

/// A JSON body; malformed or invalid bodies are a 400 in the API's own error
/// shape, naming the field and the rule it broke.
pub(crate) struct ApiJson<T>(pub T);

impl<State, T> FromRequest<State> for ApiJson<T>
where
    State: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = ServerError;

    async fn from_request(request: Request, state: &State) -> Result<Self, Self::Rejection> {
        let bytes = Bytes::from_request(request, state)
            .await
            .map_err(|rejection| ServerError::BadRequest(rejection.body_text()))?;
        serde_json::from_slice(&bytes)
            .map(ApiJson)
            .map_err(|error| ServerError::BadRequest(format!("invalid request body: {error}")))
    }
}

/// Query parameters, refused like [`ApiJson`] bodies.
pub(crate) struct ApiQuery<T>(pub T);

impl<State, T> FromRequestParts<State> for ApiQuery<T>
where
    State: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = ServerError;

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &State,
    ) -> Result<Self, Self::Rejection> {
        Query::<T>::try_from_uri(&parts.uri)
            .map(|Query(value)| ApiQuery(value))
            .map_err(|rejection| ServerError::BadRequest(rejection.body_text()))
    }
}

pub(crate) fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw_header = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    if raw_header.len() >= 7 && raw_header[..7].eq_ignore_ascii_case("bearer ") {
        Some(raw_header[7..].trim())
    } else {
        // Non-Bearer scheme: pass a marker that never matches, so
        // authentication fails closed.
        Some("!")
    }
}

pub fn rest_routes() -> Router<Arc<MnemosyneService>> {
    Router::new()
        .route("/healthz", get(health_check))
        .route("/v1/session", get(handle_session))
        .route("/v1/converse", post(handle_converse))
        .route("/v1/search", post(handle_search))
        .route(
            "/v1/entries/{*entry_path}",
            get(handle_read_entry)
                .patch(handle_update_entry)
                .delete(handle_delete_entry),
        )
        .route("/v1/inbox", get(handle_list_inbox).post(handle_write_inbox))
        .route("/v1/inbox/review", post(handle_review_inbox))
        .route("/v1/inbox/merge-draft", post(handle_draft_merge))
        .route("/v1/ingest", post(handle_ingest))
        .route(
            "/v1/ingest/file",
            post(handle_ingest_file).layer(axum::extract::DefaultBodyLimit::max(
                crate::service::MAX_FILE_BYTES + 1,
            )),
        )
        .route(
            "/v1/transcribe",
            post(handle_transcribe).layer(axum::extract::DefaultBodyLimit::max(
                crate::service::MAX_FILE_BYTES + 1,
            )),
        )
        .route("/v1/ingest/jobs", get(handle_ingest_jobs))
        .route(
            "/v1/ingest/jobs/{job_id}",
            get(handle_ingest_job).delete(handle_cancel_ingest_job),
        )
        .route("/v1/graph", get(handle_graph))
        .route("/v1/commitments", get(handle_list_commitments))
        .route("/v1/commitments/complete", post(handle_complete_commitment))
        .route(
            "/v1/notifications/preferences",
            get(handle_get_preferences).put(handle_update_preferences),
        )
        .route(
            "/v1/reminders",
            get(handle_list_reminders).post(handle_set_reminder),
        )
        .route("/v1/reminders/upcoming", get(handle_upcoming_reminders))
        .route(
            "/v1/reminders/upcoming/{reminder_id}",
            axum::routing::delete(handle_cancel_reminder),
        )
        .route(
            "/v1/reminders/{event_id}/snooze",
            post(handle_snooze_reminder),
        )
        .route("/v1/reminders/{event_id}/done", post(handle_reminder_done))
        .route("/v1/admin", get(handle_admin_overview))
        .route("/v1/admin/actions", post(handle_admin_action))
        .route("/v1/admin/history", get(handle_admin_history))
        .route(
            "/v1/admin/providers/{provider}/models",
            get(handle_provider_models),
        )
}

async fn health_check() -> Json<serde_json::Value> {
    Json(json!({ "status": "ok" }))
}

async fn handle_session(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
) -> Result<Json<SessionView>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.session(token).await?))
}

async fn handle_converse(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Json(request): Json<ConverseRequest>,
) -> Result<Json<ConverseResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.converse(token, request).await?))
}

async fn handle_search(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<SearchRequest>,
) -> Result<Json<SearchResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    let response = service.search(token, request).await?;
    Ok(Json(response))
}

async fn handle_read_entry(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(entry_path): Path<String>,
) -> Result<Json<EntryView>, ServerError> {
    let token = extract_bearer_token(&headers);
    let trimmed_path = entry_path.trim_start_matches('/');
    let entry = service.read_entry(token, trimmed_path).await?;
    Ok(Json(entry))
}

async fn handle_update_entry(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(entry_path): Path<String>,
    ApiJson(request): ApiJson<UpdateEntryRequest>,
) -> Result<Json<UpdateEntryResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    let path = EntryPath::new(entry_path.trim_start_matches('/'))?;
    Ok(Json(service.update_entry(token, path, request).await?))
}

async fn handle_delete_entry(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(entry_path): Path<String>,
) -> Result<Json<DeleteEntryResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    let path = EntryPath::new(entry_path.trim_start_matches('/'))?;
    Ok(Json(service.delete_entry(token, path).await?))
}

async fn handle_write_inbox(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<WriteInboxRequest>,
) -> Result<(StatusCode, Json<WriteInboxResponse>), ServerError> {
    let token = extract_bearer_token(&headers);
    let response = service.write_inbox(token, request).await?;
    let status = match response.outcome {
        ProposalOutcome::Proposed => StatusCode::CREATED,
        ProposalOutcome::Duplicate => StatusCode::OK,
    };
    Ok((status, Json(response)))
}

async fn handle_ingest(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<IngestRequest>,
) -> Result<(StatusCode, Json<IngestJobView>), ServerError> {
    let token = extract_bearer_token(&headers);
    let job = service.ingest(token, request).await?;
    Ok((StatusCode::ACCEPTED, Json(job)))
}

/// The body's media type, unless it says nothing.
fn media_type_of(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
        .filter(|media_type| media_type != "application/octet-stream")
}

/// Any file as the body; the query says its name and where it came from.
async fn handle_ingest_file(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiQuery(params): ApiQuery<crate::service::IngestFileParams>,
    body: Bytes,
) -> Result<(StatusCode, Json<crate::service::IngestFileResponse>), ServerError> {
    let token = extract_bearer_token(&headers);
    let upload = crate::service::FileUpload {
        file_name: params.file_name.clone(),
        media_type: media_type_of(&headers),
        bytes: body.to_vec(),
    };
    let response = service.ingest_file(token, params, upload).await?;
    Ok((StatusCode::ACCEPTED, Json(response)))
}

async fn handle_transcribe(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiQuery(params): ApiQuery<crate::service::TranscribeParams>,
    body: Bytes,
) -> Result<Json<crate::service::TranscribeResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    let upload = crate::service::FileUpload {
        file_name: params.file_name,
        media_type: media_type_of(&headers),
        bytes: body.to_vec(),
    };
    Ok(Json(service.transcribe(token, upload).await?))
}

async fn handle_ingest_jobs(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiQuery(query): ApiQuery<IngestJobsQuery>,
) -> Result<Json<IngestJobsResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.ingest_jobs(token, query).await?))
}

async fn handle_ingest_job(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(job_id): Path<String>,
) -> Result<Json<IngestJobView>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.ingest_job(token, &job_id).await?))
}

async fn handle_cancel_ingest_job(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(job_id): Path<String>,
) -> Result<Json<IngestJobView>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.cancel_ingest_job(token, &job_id).await?))
}

async fn handle_list_inbox(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiQuery(page): ApiQuery<PageQuery>,
) -> Result<Json<ListInboxResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    let response = service.list_inbox(token, page).await?;
    Ok(Json(response))
}

async fn handle_review_inbox(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<ReviewInboxRequest>,
) -> Result<Json<ReviewInboxResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    let response = service.review_inbox(token, request).await?;
    Ok(Json(response))
}

async fn handle_draft_merge(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<MergeDraftRequest>,
) -> Result<Json<MergeDraftResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    let response = service.draft_merge(token, request).await?;
    Ok(Json(response))
}

async fn handle_graph(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiQuery(options): ApiQuery<GraphOptions>,
) -> Result<Json<GraphView>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.knowledge_graph(token, options).await?))
}

async fn handle_list_commitments(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiQuery(params): ApiQuery<CommitmentsQueryParams>,
) -> Result<Json<ListCommitmentsResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    let response = service.list_commitments(token, params.options()).await?;
    Ok(Json(response))
}

async fn handle_complete_commitment(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<CompleteCommitmentRequest>,
) -> Result<Json<CompleteCommitmentResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    let response = service.complete_commitment(token, request).await?;
    Ok(Json(response))
}

async fn handle_get_preferences(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
) -> Result<Json<NotificationPreferenceView>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.notification_preferences(token).await?))
}

async fn handle_update_preferences(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiJson(update): ApiJson<NotificationPreferenceUpdate>,
) -> Result<Json<NotificationPreferenceView>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(
        service
            .update_notification_preferences(token, update)
            .await?,
    ))
}

async fn handle_set_reminder(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<SetReminderRequest>,
) -> Result<(StatusCode, Json<SetReminderView>), ServerError> {
    let token = extract_bearer_token(&headers);
    let view = service.set_reminder(token, request).await?;
    Ok((StatusCode::CREATED, Json(view)))
}

async fn handle_upcoming_reminders(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiQuery(page): ApiQuery<PageQuery>,
) -> Result<Json<UpcomingRemindersResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.upcoming_reminders(token, page).await?))
}

async fn handle_cancel_reminder(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(reminder_id): Path<String>,
) -> Result<Json<SetReminderView>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.cancel_reminder(token, &reminder_id).await?))
}

async fn handle_snooze_reminder(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(event_id): Path<String>,
    body: Bytes,
) -> Result<Json<SetReminderView>, ServerError> {
    let token = extract_bearer_token(&headers);
    // The body is optional: no body snoozes for the default wait.
    let request: SnoozeRequest = if body.iter().all(u8::is_ascii_whitespace) {
        SnoozeRequest::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|error| ServerError::BadRequest(format!("invalid request body: {error}")))?
    };
    Ok(Json(
        service.snooze_reminder(token, &event_id, request).await?,
    ))
}

async fn handle_reminder_done(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(event_id): Path<String>,
) -> Result<Json<serde_json::Value>, ServerError> {
    let token = extract_bearer_token(&headers);
    let done_at = service.reminder_done(token, &event_id).await?;
    Ok(Json(json!({ "event_id": event_id, "done_at": done_at })))
}

async fn handle_list_reminders(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiQuery(params): ApiQuery<RemindersQueryParams>,
) -> Result<Json<ListRemindersResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.list_reminders(token, params).await?))
}

async fn handle_admin_overview(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
) -> Result<Json<AdminOverview>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.admin_overview(token).await?))
}

async fn handle_admin_action(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiJson(action): ApiJson<AdminAction>,
) -> Result<Json<AdminOutcome>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.administer(token, action).await?))
}

async fn handle_admin_history(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiQuery(params): ApiQuery<HistoryQueryParams>,
) -> Result<Json<HistoryPage>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.admin_history(token, params).await?))
}

async fn handle_provider_models(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(provider): Path<String>,
) -> Result<Json<ProviderModels>, ServerError> {
    let token = extract_bearer_token(&headers);
    let provider = ProviderName::new(&provider)
        .map_err(|error| ServerError::BadRequest(format!("provider: {error}")))?;
    Ok(Json(service.provider_models(token, &provider).await?))
}
