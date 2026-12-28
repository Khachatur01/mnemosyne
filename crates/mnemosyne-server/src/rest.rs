use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{FromRequest, FromRequestParts, Path, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use mnemosyne_core::{ChangeSet, ChangeSetId, EntryId, ProviderName, TriggerId};
use mnemosyne_notify::{BriefingReport, Trigger};
use mnemosyne_store::ResolveEntityOutcome;
use mnemosyne_tables::{QuerySpec, RowId, TableSlug};
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::admin::{
    AdminAction, AdminOutcome, AdminOverview, HistoryPage, HistoryQueryParams, ProviderModels,
};
use crate::api_types::{
    AlterTableRequest, AnalyzeRequest, ArchiveRowQuery, ArchiveRowResponse, AskRequest,
    AttachmentParams, AttachmentUploadResponse, BriefingQuery, CaptureRequest,
    CommitChangeSetRequest, ConverseRequest, ConverseResponse, CreateEntryRequest,
    CreateTableRequest, CreateTriggerRequest, DeleteEntryQuery, DeleteEntryResponse,
    EntityDossierResponse, EntityHistoryQuery, EntityHistoryResponse, EntryView, ExportOptions,
    IngestJobView, IngestJobsQuery, IngestJobsResponse, IngestRequest, InsertRowRequest,
    JsonExportSnapshot, ListChangeSetsQuery, ListChangeSetsResponse, ListRemindersResponse,
    ListTablesQuery, ListTablesResponse, ListTriggersQuery, ListTriggersResponse,
    MergeEntitiesRequest, MergeEntitiesResponse, NotificationPreferenceUpdate,
    NotificationPreferenceView, ObsidianExportBundle, RejectChangeSetRequest, RemindersQueryParams,
    ResolveChangeSetRequest, ResolveEntityQuery, SearchRequest, SearchResponse, SessionView,
    SetReminderRequest, SetReminderView, SnoozeRequest, SnoozeTriggerRequest, TableQueryResponse,
    TableRowView, TableView, TriggerDetailView, UpcomingQuery, UpcomingRemindersResponse,
    UpdateEntryRequest, UpdateRowRequest, WorldAnalysisResponse,
};
use crate::error::ServerError;
use crate::graph::{GraphOptions, GraphView};
use crate::service::MnemosyneService;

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
        Some("!")
    }
}

pub fn rest_routes() -> Router<Arc<MnemosyneService>> {
    Router::new()
        .route("/healthz", get(health_check))
        .route("/v1/session", get(handle_session))
        .route("/v1/converse", post(handle_converse))
        .route("/v1/search", post(handle_search))
        .route("/v1/entries", post(handle_create_entry))
        .route(
            "/v1/entries/{entry_id}",
            get(handle_get_entry)
                .patch(handle_update_entry)
                .delete(handle_delete_entry),
        )
        .route("/v1/entities/resolve", get(handle_resolve_entity))
        .route("/v1/entities/merge", post(handle_merge_entities))
        .route(
            "/v1/entities/{entry_id}/history",
            get(handle_entity_history),
        )
        .route(
            "/v1/entities/{entry_id}/dossier",
            get(handle_entity_dossier),
        )
        .route(
            "/v1/tables",
            get(handle_list_tables).post(handle_create_table),
        )
        .route("/v1/tables/query", post(handle_query_tables))
        .route(
            "/v1/tables/{slug}",
            get(handle_get_table)
                .patch(handle_alter_table)
                .delete(handle_archive_table),
        )
        .route("/v1/tables/{slug}/rows", post(handle_insert_row))
        .route(
            "/v1/tables/{slug}/rows/{row_id}",
            get(handle_get_row)
                .patch(handle_update_row)
                .delete(handle_archive_row),
        )
        .route(
            "/v1/attachments",
            post(handle_put_attachment).layer(axum::extract::DefaultBodyLimit::max(
                crate::service::MAX_FILE_BYTES + 1,
            )),
        )
        .route("/v1/attachments/{sha256}", get(handle_get_attachment))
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
        .route("/v1/capture", post(handle_capture))
        .route("/v1/changesets", get(handle_list_changesets))
        .route("/v1/changesets/{changeset_id}", get(handle_get_changeset))
        .route(
            "/v1/changesets/{changeset_id}/resolve",
            post(handle_resolve_changeset),
        )
        .route(
            "/v1/changesets/{changeset_id}/commit",
            post(handle_commit_changeset),
        )
        .route(
            "/v1/changesets/{changeset_id}/reject",
            post(handle_reject_changeset),
        )
        .route(
            "/v1/changesets/{changeset_id}/revert",
            post(handle_revert_changeset),
        )
        .route("/v1/graph", get(handle_graph))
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
            "/v1/reminders/upcoming/{reminder_id}/done",
            post(handle_finish_reminder),
        )
        .route(
            "/v1/reminders/{event_id}/snooze",
            post(handle_snooze_reminder),
        )
        .route("/v1/reminders/{event_id}/done", post(handle_reminder_done))
        .route(
            "/v1/triggers",
            get(handle_list_triggers).post(handle_create_trigger),
        )
        .route("/v1/triggers/{trigger_id}", get(handle_get_trigger))
        .route("/v1/triggers/{trigger_id}/done", post(handle_done_trigger))
        .route(
            "/v1/triggers/{trigger_id}/snooze",
            post(handle_snooze_trigger),
        )
        .route(
            "/v1/triggers/{trigger_id}/dismiss",
            post(handle_dismiss_trigger),
        )
        .route("/v1/briefing", get(handle_get_briefing))
        .route("/v1/ask", post(handle_ask))
        .route("/v1/analyze", post(handle_analyze))
        .route("/v1/export/obsidian", post(handle_export_obsidian))
        .route("/v1/export/json", post(handle_export_json))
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
    ApiJson(request): ApiJson<ConverseRequest>,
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

async fn handle_create_entry(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<CreateEntryRequest>,
) -> Result<(StatusCode, Json<EntryView>), ServerError> {
    let token = extract_bearer_token(&headers);
    let view = service.create_entry(token, request).await?;
    Ok((StatusCode::CREATED, Json(view)))
}

async fn handle_get_entry(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(raw_entry_id): Path<String>,
) -> Result<Json<EntryView>, ServerError> {
    let token = extract_bearer_token(&headers);
    let entry_id = EntryId::new(&raw_entry_id)?;
    Ok(Json(service.get_entry(token, &entry_id).await?))
}

async fn handle_update_entry(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(raw_entry_id): Path<String>,
    ApiJson(request): ApiJson<UpdateEntryRequest>,
) -> Result<Json<EntryView>, ServerError> {
    let token = extract_bearer_token(&headers);
    let entry_id = EntryId::new(&raw_entry_id)?;
    Ok(Json(service.update_entry(token, &entry_id, request).await?))
}

async fn handle_delete_entry(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(raw_entry_id): Path<String>,
    ApiQuery(query): ApiQuery<DeleteEntryQuery>,
) -> Result<Json<DeleteEntryResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    let entry_id = EntryId::new(&raw_entry_id)?;
    Ok(Json(service.delete_entry(token, &entry_id, query).await?))
}

async fn handle_resolve_entity(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiQuery(query): ApiQuery<ResolveEntityQuery>,
) -> Result<Json<ResolveEntityOutcome>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.resolve_entity(token, query).await?))
}

async fn handle_merge_entities(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<MergeEntitiesRequest>,
) -> Result<Json<MergeEntitiesResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.merge_entities(token, request).await?))
}

async fn handle_entity_history(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(raw_entry_id): Path<String>,
    ApiQuery(query): ApiQuery<EntityHistoryQuery>,
) -> Result<Json<EntityHistoryResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    let entry_id = EntryId::new(&raw_entry_id)?;
    Ok(Json(service.entity_history(token, &entry_id, query).await?))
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

fn media_type_of(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
        .filter(|media_type| media_type != "application/octet-stream")
}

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
    Ok(Json(
        service
            .transcribe(token, params.sensitive.unwrap_or(false), upload)
            .await?,
    ))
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

async fn handle_graph(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiQuery(options): ApiQuery<GraphOptions>,
) -> Result<Json<GraphView>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.knowledge_graph(token, options).await?))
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
    ApiQuery(query): ApiQuery<UpcomingQuery>,
) -> Result<Json<UpcomingRemindersResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.upcoming_reminders(token, query).await?))
}

async fn handle_finish_reminder(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(reminder_id): Path<String>,
) -> Result<Json<SetReminderView>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.finish_reminder(token, &reminder_id).await?))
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

async fn handle_entity_dossier(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(raw_entry_id): Path<String>,
) -> Result<Json<EntityDossierResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    let entry_id = EntryId::new(&raw_entry_id)?;
    Ok(Json(service.entity_dossier(token, &entry_id).await?))
}

async fn handle_list_tables(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiQuery(query): ApiQuery<ListTablesQuery>,
) -> Result<Json<ListTablesResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.list_tables(token, query).await?))
}

async fn handle_create_table(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<CreateTableRequest>,
) -> Result<(StatusCode, Json<TableView>), ServerError> {
    let token = extract_bearer_token(&headers);
    let view = service.create_table(token, request).await?;
    Ok((StatusCode::CREATED, Json(view)))
}

async fn handle_get_table(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(raw_slug): Path<String>,
) -> Result<Json<TableView>, ServerError> {
    let token = extract_bearer_token(&headers);
    let slug = TableSlug::new(&raw_slug)?;
    Ok(Json(service.get_table(token, &slug).await?))
}

async fn handle_alter_table(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(raw_slug): Path<String>,
    ApiJson(request): ApiJson<AlterTableRequest>,
) -> Result<Json<TableView>, ServerError> {
    let token = extract_bearer_token(&headers);
    let slug = TableSlug::new(&raw_slug)?;
    Ok(Json(service.alter_table(token, &slug, request).await?))
}

async fn handle_archive_table(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(raw_slug): Path<String>,
) -> Result<Json<TableView>, ServerError> {
    let token = extract_bearer_token(&headers);
    let slug = TableSlug::new(&raw_slug)?;
    Ok(Json(service.archive_table(token, &slug).await?))
}

async fn handle_insert_row(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(raw_slug): Path<String>,
    ApiJson(request): ApiJson<InsertRowRequest>,
) -> Result<(StatusCode, Json<TableRowView>), ServerError> {
    let token = extract_bearer_token(&headers);
    let slug = TableSlug::new(&raw_slug)?;
    let row = service.insert_row(token, &slug, request).await?;
    Ok((StatusCode::CREATED, Json(row)))
}

async fn handle_get_row(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path((raw_slug, raw_row_id)): Path<(String, String)>,
) -> Result<Json<TableRowView>, ServerError> {
    let token = extract_bearer_token(&headers);
    let slug = TableSlug::new(&raw_slug)?;
    let row_id = RowId::new(&raw_row_id)?;
    Ok(Json(service.get_row(token, &slug, &row_id).await?))
}

async fn handle_update_row(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path((raw_slug, raw_row_id)): Path<(String, String)>,
    ApiJson(request): ApiJson<UpdateRowRequest>,
) -> Result<Json<TableRowView>, ServerError> {
    let token = extract_bearer_token(&headers);
    let slug = TableSlug::new(&raw_slug)?;
    let row_id = RowId::new(&raw_row_id)?;
    Ok(Json(
        service.update_row(token, &slug, &row_id, request).await?,
    ))
}

async fn handle_archive_row(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path((raw_slug, raw_row_id)): Path<(String, String)>,
    ApiQuery(query): ApiQuery<ArchiveRowQuery>,
) -> Result<Json<ArchiveRowResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    let slug = TableSlug::new(&raw_slug)?;
    let row_id = RowId::new(&raw_row_id)?;
    Ok(Json(
        service.archive_row(token, &slug, &row_id, query).await?,
    ))
}

async fn handle_query_tables(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiJson(spec): ApiJson<QuerySpec>,
) -> Result<Json<TableQueryResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.query_tables(token, spec).await?))
}

async fn handle_put_attachment(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiQuery(params): ApiQuery<AttachmentParams>,
    body: Bytes,
) -> Result<(StatusCode, Json<AttachmentUploadResponse>), ServerError> {
    let token = extract_bearer_token(&headers);
    let header_mime = media_type_of(&headers);
    let meta = service
        .put_attachment(token, params, header_mime.as_deref(), &body)
        .await?;
    Ok((StatusCode::CREATED, Json(meta)))
}

async fn handle_get_attachment(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(sha256): Path<String>,
) -> Result<impl IntoResponse, ServerError> {
    let token = extract_bearer_token(&headers);
    let (bytes, meta) = service.get_attachment(token, &sha256).await?;
    Ok((StatusCode::OK, [(header::CONTENT_TYPE, meta.mime)], bytes))
}

async fn handle_capture(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<CaptureRequest>,
) -> Result<(StatusCode, Json<ChangeSet>), ServerError> {
    let token = extract_bearer_token(&headers);
    let changeset = service.capture(token, request).await?;
    Ok((StatusCode::CREATED, Json(changeset)))
}

async fn handle_list_changesets(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiQuery(query): ApiQuery<ListChangeSetsQuery>,
) -> Result<Json<ListChangeSetsResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.list_changesets(token, query).await?))
}

async fn handle_get_changeset(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(raw_changeset_id): Path<String>,
) -> Result<Json<ChangeSet>, ServerError> {
    let token = extract_bearer_token(&headers);
    let changeset_id = ChangeSetId::new(&raw_changeset_id)?;
    Ok(Json(service.get_changeset(token, &changeset_id).await?))
}

async fn handle_resolve_changeset(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(raw_changeset_id): Path<String>,
    ApiJson(request): ApiJson<ResolveChangeSetRequest>,
) -> Result<Json<ChangeSet>, ServerError> {
    let token = extract_bearer_token(&headers);
    let changeset_id = ChangeSetId::new(&raw_changeset_id)?;
    Ok(Json(
        service
            .resolve_changeset(token, &changeset_id, request)
            .await?,
    ))
}

async fn handle_commit_changeset(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(raw_changeset_id): Path<String>,
    body: Bytes,
) -> Result<Json<ChangeSet>, ServerError> {
    let token = extract_bearer_token(&headers);
    let changeset_id = ChangeSetId::new(&raw_changeset_id)?;
    let request: CommitChangeSetRequest = if body.iter().all(u8::is_ascii_whitespace) {
        CommitChangeSetRequest::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|error| ServerError::BadRequest(format!("invalid request body: {error}")))?
    };
    Ok(Json(
        service
            .commit_changeset(token, &changeset_id, request)
            .await?,
    ))
}

async fn handle_reject_changeset(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(raw_changeset_id): Path<String>,
    body: Bytes,
) -> Result<Json<ChangeSet>, ServerError> {
    let token = extract_bearer_token(&headers);
    let changeset_id = ChangeSetId::new(&raw_changeset_id)?;
    let request: RejectChangeSetRequest = if body.iter().all(u8::is_ascii_whitespace) {
        RejectChangeSetRequest::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|error| ServerError::BadRequest(format!("invalid request body: {error}")))?
    };
    Ok(Json(
        service
            .reject_changeset(token, &changeset_id, request)
            .await?,
    ))
}

async fn handle_revert_changeset(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(raw_changeset_id): Path<String>,
) -> Result<Json<ChangeSet>, ServerError> {
    let token = extract_bearer_token(&headers);
    let changeset_id = ChangeSetId::new(&raw_changeset_id)?;
    Ok(Json(service.revert_changeset(token, &changeset_id).await?))
}

async fn handle_create_trigger(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<CreateTriggerRequest>,
) -> Result<(StatusCode, Json<Trigger>), ServerError> {
    let token = extract_bearer_token(&headers);
    let trigger = service.create_trigger(token, request).await?;
    Ok((StatusCode::CREATED, Json(trigger)))
}

async fn handle_list_triggers(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiQuery(query): ApiQuery<ListTriggersQuery>,
) -> Result<Json<ListTriggersResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.list_triggers(token, query).await?))
}

async fn handle_get_trigger(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(raw_trigger_id): Path<String>,
) -> Result<Json<TriggerDetailView>, ServerError> {
    let token = extract_bearer_token(&headers);
    let trigger_id = TriggerId::new(&raw_trigger_id)?;
    Ok(Json(service.get_trigger(token, &trigger_id).await?))
}

async fn handle_done_trigger(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(raw_trigger_id): Path<String>,
) -> Result<Json<Trigger>, ServerError> {
    let token = extract_bearer_token(&headers);
    let trigger_id = TriggerId::new(&raw_trigger_id)?;
    Ok(Json(service.done_trigger(token, &trigger_id).await?))
}

async fn handle_snooze_trigger(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(raw_trigger_id): Path<String>,
    body: Bytes,
) -> Result<Json<Trigger>, ServerError> {
    let token = extract_bearer_token(&headers);
    let trigger_id = TriggerId::new(&raw_trigger_id)?;
    let request: SnoozeTriggerRequest = if body.iter().all(u8::is_ascii_whitespace) {
        SnoozeTriggerRequest::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|error| ServerError::BadRequest(format!("invalid request body: {error}")))?
    };
    Ok(Json(
        service.snooze_trigger(token, &trigger_id, request).await?,
    ))
}

async fn handle_dismiss_trigger(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    Path(raw_trigger_id): Path<String>,
) -> Result<Json<Trigger>, ServerError> {
    let token = extract_bearer_token(&headers);
    let trigger_id = TriggerId::new(&raw_trigger_id)?;
    Ok(Json(service.dismiss_trigger(token, &trigger_id).await?))
}

async fn handle_get_briefing(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiQuery(query): ApiQuery<BriefingQuery>,
) -> Result<Json<BriefingReport>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.get_briefing(token, query).await?))
}

async fn handle_ask(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<AskRequest>,
) -> Result<Json<WorldAnalysisResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.ask_world(token, request).await?))
}

async fn handle_analyze(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    ApiJson(request): ApiJson<AnalyzeRequest>,
) -> Result<Json<WorldAnalysisResponse>, ServerError> {
    let token = extract_bearer_token(&headers);
    Ok(Json(service.analyze_world(token, request).await?))
}

fn parse_optional_export_options(body: &Bytes) -> Result<ExportOptions, ServerError> {
    if body.iter().all(u8::is_ascii_whitespace) {
        Ok(ExportOptions::default())
    } else {
        serde_json::from_slice(body)
            .map_err(|error| ServerError::BadRequest(format!("invalid request body: {error}")))
    }
}

async fn handle_export_obsidian(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<ObsidianExportBundle>, ServerError> {
    let token = extract_bearer_token(&headers);
    let options = parse_optional_export_options(&body)?;
    Ok(Json(service.export_obsidian(token, options).await?))
}

async fn handle_export_json(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<JsonExportSnapshot>, ServerError> {
    let token = extract_bearer_token(&headers);
    let options = parse_optional_export_options(&body)?;
    Ok(Json(service.export_json(token, options).await?))
}
