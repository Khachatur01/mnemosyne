use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{FromRequest, FromRequestParts, Path, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use mnemosyne_core::{ProviderName, SpaceId};
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::admin::{
    AdminAction, AdminOutcome, AdminOverview, AuditLogQueryParams, AuditPage, HistoryPage,
    HistoryQueryParams, ProviderModels,
};
use crate::api_types::{
    CommitmentsQueryParams, CompleteCommitmentRequest, CompleteCommitmentResponse, EntryView,
    IngestJobView, IngestJobsQuery, IngestJobsResponse, IngestRequest, LinkCodeView,
    LinkedAccountView, ListCommitmentsResponse, ListInboxResponse, ListRemindersResponse,
    MergeDraftRequest, MergeDraftResponse, NotificationPreferenceUpdate,
    NotificationPreferenceView, PageQuery, ProposalOutcome, RedeemLinkCodeRequest,
    RemindersQueryParams, ReviewInboxRequest, ReviewInboxResponse, SearchRequest, SearchResponse,
    SessionView, SetReminderRequest, SetReminderView, SnoozeRequest, UnlinkView,
    UpcomingRemindersResponse, WriteInboxRequest, WriteInboxResponse,
};
use crate::error::ServerError;
use crate::graph::{GraphQueryParams, GraphView};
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
        // Non-Bearer scheme: pass a short invalid marker so authentication fails
        // closed with `MalformedToken` and records a denied audit event.
        Some("!")
    }
}

pub fn rest_routes() -> Router<Arc<MnemosyneService>> {
    Router::new()
        .route("/healthz", get(health_check))
        .route("/v1/session", get(handle_session))
        .route("/v1/search", post(handle_search))
        .route(
            "/v1/spaces/{space_id}/entries/{*entry_path}",
            get(handle_read_entry),
        )
        .route(
            "/v1/spaces/{space_id}/inbox",
            get(handle_list_inbox).post(handle_write_inbox),
        )
        .route(
            "/v1/spaces/{space_id}/inbox/review",
            post(handle_review_inbox),
        )
        .route(
            "/v1/spaces/{space_id}/inbox/merge-draft",
            post(handle_draft_merge),
        )
        .route("/v1/spaces/{space_id}/ingest", post(handle_ingest))
        .route("/v1/ingest/jobs", get(handle_ingest_jobs))
        .route(
            "/v1/ingest/jobs/{job_id}",
            get(handle_ingest_job).delete(handle_cancel_ingest_job),
        )
        .route("/v1/graph", get(handle_graph))
        .route("/v1/commitments", get(handle_list_commitments))
        .route(
            "/v1/spaces/{space_id}/commitments",
            get(handle_list_space_commitments),
        )
        .route(
            "/v1/spaces/{space_id}/commitments/complete",
            post(handle_complete_commitment),
        )
        .route(
            "/v1/notifications/preferences",
            get(handle_get_preferences).put(handle_update_preferences),
        )
        .route(
            "/v1/notifications/link-codes",
            post(handle_create_link_code),
        )
        .route("/v1/notifications/link", delete(handle_unlink_chat))
        .route("/v1/link-codes/redeem", post(handle_redeem_link_code))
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
        .route("/v1/admin/audit", get(handle_admin_audit))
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
    Path((space_id, entry_path)): Path<(String, String)>,
) -> Result<Json<EntryView>, ServerError> {
    let token = extract_bearer_token(&headers);
    let trimmed_path = entry_path.trim_start_matches('/');
    let entry = service.read_entry(token, &space_id, trimmed_path).await?;
    Ok(Json(entry))
}

async fn handle_write_inbox(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(space_id): Path<String>,
    ApiJson(request): ApiJson<WriteInboxRequest>,
) -> Result<(StatusCode, Json<WriteInboxResponse>), ServerError> {
    let token = extract_bearer_token(&headers);
    let response = service.write_inbox(token, &space_id, request).await?;
    let status = match response.outcome {
        ProposalOutcome::Proposed => StatusCode::CREATED,
        ProposalOutcome::Duplicate => StatusCode::OK,
    };
    Ok((status, Json(response)))
}

async fn handle_ingest(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(space_id): Path<String>,
    ApiJson(request): ApiJson<IngestRequest>,
) -> Result<(StatusCode, Json<IngestJobView>), ServerError> {
    let token = extract_bearer_token(&headers);
    let job = service.ingest(token, &space_id, request).await?;
    Ok((StatusCode::ACCEPTED, Json(job)))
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
    Path(space_id): Path<String>,
    ApiQuery(page): ApiQuery<PageQuery>,
) -> Result<Json<ListInboxResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    let response = service.list_inbox(token, &space_id, page).await?;
    Ok(Json(response))
}

async fn handle_review_inbox(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(space_id): Path<String>,
    ApiJson(request): ApiJson<ReviewInboxRequest>,
) -> Result<Json<ReviewInboxResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    let response = service.review_inbox(token, &space_id, request).await?;
    Ok(Json(response))
}

async fn handle_draft_merge(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(space_id): Path<String>,
    ApiJson(request): ApiJson<MergeDraftRequest>,
) -> Result<Json<MergeDraftResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    let response = service.draft_merge(token, &space_id, request).await?;
    Ok(Json(response))
}

async fn handle_graph(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiQuery(params): ApiQuery<GraphQueryParams>,
) -> Result<Json<GraphView>, ServerError> {
    let token = extract_bearer_token(&headers);
    let spaces = params.spaces()?;
    Ok(Json(
        service
            .knowledge_graph(token, &spaces, params.options())
            .await?,
    ))
}

async fn handle_list_commitments(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiQuery(params): ApiQuery<CommitmentsQueryParams>,
) -> Result<Json<ListCommitmentsResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    let mut requested = Vec::new();
    if let Some(single) = params
        .space
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        requested.push(SpaceId::new(single)?);
    }
    if let Some(csv) = params.spaces.as_deref() {
        for raw_item in csv.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let parsed = SpaceId::new(raw_item)?;
            if !requested.contains(&parsed) {
                requested.push(parsed);
            }
        }
    }
    let explicit_spaces = (!requested.is_empty()).then_some(requested.as_slice());
    let response = service
        .list_commitments(token, explicit_spaces, params.options())
        .await?;
    Ok(Json(response))
}

async fn handle_list_space_commitments(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(raw_space_id): Path<String>,
    ApiQuery(params): ApiQuery<CommitmentsQueryParams>,
) -> Result<Json<ListCommitmentsResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    let space_id = SpaceId::new(&raw_space_id)?;
    let requested = [space_id];
    let response = service
        .list_commitments(token, Some(&requested), params.options())
        .await?;
    Ok(Json(response))
}

async fn handle_complete_commitment(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(space_id): Path<String>,
    ApiJson(request): ApiJson<CompleteCommitmentRequest>,
) -> Result<Json<CompleteCommitmentResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    let response = service
        .complete_commitment(token, &space_id, request)
        .await?;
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

async fn handle_admin_audit(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiQuery(params): ApiQuery<AuditLogQueryParams>,
) -> Result<Json<AuditPage>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.admin_audit_log(token, params).await?))
}

async fn handle_create_link_code(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
) -> Result<(StatusCode, Json<LinkCodeView>), ServerError> {
    let token = extract_bearer_token(&headers);
    Ok((
        StatusCode::CREATED,
        Json(service.create_link_code(token).await?),
    ))
}

async fn handle_redeem_link_code(
    State(service): State<Arc<MnemosyneService>>,
    ApiJson(request): ApiJson<RedeemLinkCodeRequest>,
) -> Result<Json<LinkedAccountView>, ServerError> {
    Ok(Json(service.redeem_link_code(request).await?))
}

async fn handle_unlink_chat(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
) -> Result<Json<UnlinkView>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.unlink_chat(token).await?))
}
