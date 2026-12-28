use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use chrono::NaiveDate;
use mnemosyne_core::{
    ChangeOp, ChangeSetId, ClarificationResponse, EntryId, EntryTypeName, FieldName, Line,
    ProviderName, TriggerId,
};
use mnemosyne_tables::{AlterTableOp, ColumnName, QuerySpec, RowId, TableSlug};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::admin::{AdminAction, HistoryQueryParams};
use crate::api_types::{
    AlterTableRequest, AnalyzeRequest, ArchiveRowQuery, AskRequest, AttachmentParams,
    AttachmentUploadResponse, BriefingQuery, CaptureRequest, CommitChangeSetRequest,
    ConverseRequest, CreateEntryRequest, CreateTableRequest, CreateTriggerRequest,
    DeleteEntryQuery, EntityHistoryQuery, ExportOptions, IngestRequest, InsertRowRequest,
    ListChangeSetsQuery, ListTablesQuery, ListTriggersQuery, MergeEntitiesRequest,
    NotificationPreferenceUpdate, Patch, RejectChangeSetRequest, RemindersQueryParams,
    ResolveChangeSetRequest, ResolveEntityQuery, SearchRequest, SetReminderRequest, SnoozeRequest,
    SnoozeTriggerFields, SnoozeTriggerRequest, UpcomingQuery, UpdateEntryRequest, UpdateRowRequest,
};
use crate::error::ServerError;
use crate::graph::GraphOptions;
use crate::paging::{PageOffset, PageSize};
use crate::rest::extract_bearer_token;
use crate::service::MnemosyneService;

const DEFAULT_MCP_PROTOCOL_VERSION: &str = "2025-03-26";
const SUPPORTED_MCP_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18"];

pub fn mcp_routes() -> Router<Arc<MnemosyneService>> {
    Router::new().route(
        "/mcp",
        post(handle_mcp_post)
            .get(handle_mcp_get)
            .delete(handle_mcp_delete),
    )
}

async fn handle_mcp_get(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
) -> Result<StatusCode, ServerError> {
    let token = extract_bearer_token(&headers);
    service.authenticate(token)?;
    Ok(StatusCode::METHOD_NOT_ALLOWED)
}

async fn handle_mcp_delete(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
) -> Result<StatusCode, ServerError> {
    let token = extract_bearer_token(&headers);
    service.authenticate(token)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn handle_mcp_post(
    State(service): State<Arc<MnemosyneService>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ServerError> {
    let token = extract_bearer_token(&headers);
    service.authenticate(token)?;

    let payload: Value = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(error) => {
            let err_json = json_rpc_error(Value::Null, -32700, format!("parse error: {error}"));
            return Ok(json_response(StatusCode::OK, &err_json));
        }
    };

    match payload {
        Value::Object(map) => match dispatch_single_message(&service, token, map).await {
            Some(reply) => Ok(json_response(StatusCode::OK, &reply)),
            None => Ok(StatusCode::ACCEPTED.into_response()),
        },
        Value::Array(items) => {
            if items.is_empty() {
                let err_json =
                    json_rpc_error(Value::Null, -32600, "empty JSON-RPC batch".to_owned());
                return Ok(json_response(StatusCode::OK, &err_json));
            }
            let mut replies = Vec::new();
            for item in items {
                match item {
                    Value::Object(map) => {
                        if let Some(reply) = dispatch_single_message(&service, token, map).await {
                            replies.push(reply);
                        }
                    }
                    _ => replies.push(json_rpc_error(
                        Value::Null,
                        -32600,
                        "invalid batch element".to_owned(),
                    )),
                }
            }
            if replies.is_empty() {
                Ok(StatusCode::ACCEPTED.into_response())
            } else {
                Ok(json_response(StatusCode::OK, &Value::Array(replies)))
            }
        }
        _ => {
            let err_json = json_rpc_error(
                Value::Null,
                -32600,
                "JSON-RPC payload must be an object or array".to_owned(),
            );
            Ok(json_response(StatusCode::OK, &err_json))
        }
    }
}

fn json_response(status: StatusCode, value: &Value) -> Response {
    let serialized = serde_json::to_vec(value).expect("valid JSON-RPC response");
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        serialized,
    )
        .into_response()
}

fn json_rpc_result(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn json_rpc_error(id: Value, code: i32, message: String) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    })
}

async fn dispatch_single_message(
    service: &MnemosyneService,
    raw_token: Option<&str>,
    mut message: serde_json::Map<String, Value>,
) -> Option<Value> {
    let has_id = message.contains_key("id");
    let id = message.remove("id").unwrap_or(Value::Null);

    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return has_id.then(|| {
            json_rpc_error(
                id,
                -32600,
                "missing or unsupported `jsonrpc` version".to_owned(),
            )
        });
    }

    let Some(method) = message
        .remove("method")
        .and_then(|val| val.as_str().map(ToOwned::to_owned))
    else {
        return has_id.then(|| json_rpc_error(id, -32600, "missing `method` field".to_owned()));
    };

    let params = message
        .remove("params")
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));

    if !has_id {
        return None;
    }

    match method.as_str() {
        "initialize" => {
            let requested_version = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_MCP_PROTOCOL_VERSION);
            let negotiated_version = if SUPPORTED_MCP_VERSIONS.contains(&requested_version) {
                requested_version
            } else {
                DEFAULT_MCP_PROTOCOL_VERSION
            };
            Some(json_rpc_result(
                id,
                json!({
                    "protocolVersion": negotiated_version,
                    "capabilities": {
                        "tools": {
                            "listChanged": false
                        }
                    },
                    "serverInfo": {
                        "name": "mnemosyne-server",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
            ))
        }
        "ping" => Some(json_rpc_result(id, json!({}))),
        "tools/list" => Some(json_rpc_result(id, json!({ "tools": tool_definitions() }))),
        "tools/call" => match handle_tool_call(service, raw_token, params).await {
            Ok(tool_output) => {
                let pretty_text = serde_json::to_string_pretty(&tool_output)
                    .unwrap_or_else(|_| tool_output.to_string());
                Some(json_rpc_result(
                    id,
                    json!({
                        "content": [
                            {
                                "type": "text",
                                "text": pretty_text
                            }
                        ],
                        "structuredContent": tool_output,
                        "isError": false
                    }),
                ))
            }
            Err(McpCallFailure::InvalidParams(reason)) => Some(json_rpc_error(id, -32602, reason)),
            Err(McpCallFailure::UnknownTool(name)) => {
                Some(json_rpc_error(id, -32601, format!("unknown tool `{name}`")))
            }
            Err(McpCallFailure::Server(error)) => Some(json_rpc_error(
                id,
                error.json_rpc_error_code(),
                error.to_string(),
            )),
        },
        other => Some(json_rpc_error(
            id,
            -32601,
            format!("method `{other}` not found"),
        )),
    }
}

enum McpCallFailure {
    InvalidParams(String),
    UnknownTool(String),
    Server(ServerError),
}

impl From<ServerError> for McpCallFailure {
    fn from(error: ServerError) -> Self {
        Self::Server(error)
    }
}

#[derive(Debug, Deserialize)]
struct ToolCallParams {
    name: String,
    #[serde(default = "empty_json_object")]
    arguments: Value,
}

fn empty_json_object() -> Value {
    Value::Object(serde_json::Map::new())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct McpSearchArgs {
    query: String,
    #[serde(default)]
    entry_types: Vec<EntryTypeName>,
    #[serde(default)]
    is_entity: Option<bool>,
    #[serde(default)]
    include_archived: bool,
    #[serde(default)]
    as_of_date: Option<NaiveDate>,
    #[serde(default)]
    limit: Option<PageSize>,
    #[serde(default)]
    offset: Option<PageOffset>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct McpEntryIdArgs {
    entry_id: EntryId,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct McpDeleteEntryArgs {
    entry_id: EntryId,
    #[serde(default)]
    hard: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct McpEntityHistoryArgs {
    entry_id: EntryId,
    #[serde(default)]
    field: Option<FieldName>,
    #[serde(default)]
    as_of: Option<NaiveDate>,
}

fn take_entry_id(tool: &str, arguments: &mut Value) -> Result<EntryId, McpCallFailure> {
    let raw = arguments
        .as_object_mut()
        .and_then(|fields| fields.remove("entry_id"))
        .and_then(|id| id.as_str().map(str::to_owned))
        .ok_or_else(|| McpCallFailure::InvalidParams(format!("`{tool}` needs an `entry_id`")))?;
    EntryId::new(&raw)
        .map_err(|error| McpCallFailure::InvalidParams(format!("`entry_id`: {error}")))
}

pub(crate) fn call_tool<'a>(
    service: &'a MnemosyneService,
    raw_token: Option<&'a str>,
    name: &'a str,
    arguments: Value,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, String>> + Send + 'a>> {
    Box::pin(async move {
        let params = json!({ "name": name, "arguments": arguments });
        handle_tool_call(service, raw_token, params)
            .await
            .map_err(|failure| match failure {
                McpCallFailure::InvalidParams(reason) => reason,
                McpCallFailure::UnknownTool(name) => format!("unknown tool `{name}`"),
                McpCallFailure::Server(error) => error.to_string(),
            })
    })
}

fn body<T: DeserializeOwned>(tool: &str, arguments: Value) -> Result<T, McpCallFailure> {
    serde_json::from_value(arguments).map_err(|error| {
        McpCallFailure::InvalidParams(format!("invalid `{tool}` arguments: {error}"))
    })
}

async fn handle_tool_call(
    service: &MnemosyneService,
    raw_token: Option<&str>,
    params: Value,
) -> Result<Value, McpCallFailure> {
    let parsed: ToolCallParams = serde_json::from_value(params).map_err(|error| {
        McpCallFailure::InvalidParams(format!("invalid tools/call params: {error}"))
    })?;

    match parsed.name.as_str() {
        "search" => {
            let args: McpSearchArgs = body("search", parsed.arguments)?;
            let response = service
                .search(
                    raw_token,
                    SearchRequest {
                        query: args.query,
                        entry_types: args.entry_types,
                        is_entity: args.is_entity,
                        include_archived: args.include_archived,
                        as_of_date: args.as_of_date,
                        limit: args.limit,
                        offset: args.offset,
                    },
                )
                .await?;
            Ok(serde_json::to_value(response).expect("serializable SearchResponse"))
        }
        "create_entry" => {
            let mut arguments = parsed.arguments;
            if let Some(fields) = arguments.as_object_mut() {
                fields
                    .entry("attribution")
                    .or_insert_with(|| Value::String("ai-inferred".to_owned()));
            }
            let request: CreateEntryRequest = body("create_entry", arguments)?;
            let response = service.create_entry(raw_token, request).await?;
            Ok(serde_json::to_value(response).expect("serializable EntryView"))
        }
        "get_entry" => {
            let args: McpEntryIdArgs = body("get_entry", parsed.arguments)?;
            let response = service.get_entry(raw_token, &args.entry_id).await?;
            Ok(serde_json::to_value(response).expect("serializable EntryView"))
        }
        "update_entry" => {
            let mut arguments = parsed.arguments;
            let entry_id = take_entry_id("update_entry", &mut arguments)?;
            let request: UpdateEntryRequest = body("update_entry", arguments)?;
            let response = service.update_entry(raw_token, &entry_id, request).await?;
            Ok(serde_json::to_value(response).expect("serializable EntryView"))
        }
        "delete_entry" => {
            let args: McpDeleteEntryArgs = body("delete_entry", parsed.arguments)?;
            let response = service
                .delete_entry(
                    raw_token,
                    &args.entry_id,
                    DeleteEntryQuery { hard: args.hard },
                )
                .await?;
            Ok(serde_json::to_value(response).expect("serializable DeleteEntryResponse"))
        }
        "resolve_entity" => {
            let query: ResolveEntityQuery = body("resolve_entity", parsed.arguments)?;
            let response = service.resolve_entity(raw_token, query).await?;
            Ok(serde_json::to_value(response).expect("serializable ResolveEntityOutcome"))
        }
        "merge_entities" => {
            let request: MergeEntitiesRequest = body("merge_entities", parsed.arguments)?;
            let response = service.merge_entities(raw_token, request).await?;
            Ok(serde_json::to_value(response).expect("serializable MergeEntitiesResponse"))
        }
        "entity_history" => {
            let args: McpEntityHistoryArgs = body("entity_history", parsed.arguments)?;
            let response = service
                .entity_history(
                    raw_token,
                    &args.entry_id,
                    EntityHistoryQuery {
                        field: args.field,
                        as_of: args.as_of,
                    },
                )
                .await?;
            Ok(serde_json::to_value(response).expect("serializable EntityHistoryResponse"))
        }
        "entity_dossier" => {
            let args: McpEntryIdArgs = body("entity_dossier", parsed.arguments)?;
            let response = service.entity_dossier(raw_token, &args.entry_id).await?;
            Ok(serde_json::to_value(response).expect("serializable EntityDossierResponse"))
        }
        "list_tables" => {
            let query: ListTablesQuery = body("list_tables", parsed.arguments)?;
            let response = service.list_tables(raw_token, query).await?;
            Ok(serde_json::to_value(response).expect("serializable ListTablesResponse"))
        }
        "create_table" => {
            let request: CreateTableRequest = body("create_table", parsed.arguments)?;
            let response = service.create_table(raw_token, request).await?;
            Ok(serde_json::to_value(response).expect("serializable TableView"))
        }
        "get_table" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct GetTableArgs {
                slug: TableSlug,
            }
            let args: GetTableArgs = body("get_table", parsed.arguments)?;
            let response = service.get_table(raw_token, &args.slug).await?;
            Ok(serde_json::to_value(response).expect("serializable TableView"))
        }
        "alter_table" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct AlterTableArgs {
                slug: TableSlug,
                ops: Vec<AlterTableOp>,
            }
            let args: AlterTableArgs = body("alter_table", parsed.arguments)?;
            let request =
                AlterTableRequest::try_from(crate::api_types::AlterTableFields { ops: args.ops })
                    .map_err(McpCallFailure::InvalidParams)?;
            let response = service.alter_table(raw_token, &args.slug, request).await?;
            Ok(serde_json::to_value(response).expect("serializable TableView"))
        }
        "archive_table" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct ArchiveTableArgs {
                slug: TableSlug,
            }
            let args: ArchiveTableArgs = body("archive_table", parsed.arguments)?;
            let response = service.archive_table(raw_token, &args.slug).await?;
            Ok(serde_json::to_value(response).expect("serializable TableView"))
        }
        "insert_row" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct InsertRowArgs {
                slug: TableSlug,
                cells: std::collections::BTreeMap<ColumnName, Value>,
                #[serde(default)]
                source: Option<Line>,
            }
            let args: InsertRowArgs = body("insert_row", parsed.arguments)?;
            let response = service
                .insert_row(
                    raw_token,
                    &args.slug,
                    InsertRowRequest {
                        cells: args.cells,
                        source: args.source,
                    },
                )
                .await?;
            Ok(serde_json::to_value(response).expect("serializable TableRowView"))
        }
        "get_row" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct GetRowArgs {
                slug: TableSlug,
                row_id: RowId,
            }
            let args: GetRowArgs = body("get_row", parsed.arguments)?;
            let response = service.get_row(raw_token, &args.slug, &args.row_id).await?;
            Ok(serde_json::to_value(response).expect("serializable TableRowView"))
        }
        "update_row" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct UpdateRowArgs {
                slug: TableSlug,
                row_id: RowId,
                #[serde(default)]
                cells: std::collections::BTreeMap<ColumnName, Option<Value>>,
                #[serde(default)]
                source: Option<Option<Line>>,
            }
            let args: UpdateRowArgs = body("update_row", parsed.arguments)?;
            let source_patch = args.source.map(|inner| match inner {
                Some(line) => Patch::Set(line),
                None => Patch::Clear,
            });
            let request = UpdateRowRequest::try_from(crate::api_types::UpdateRowFields {
                cells: args.cells,
                source: source_patch,
            })
            .map_err(McpCallFailure::InvalidParams)?;
            let response = service
                .update_row(raw_token, &args.slug, &args.row_id, request)
                .await?;
            Ok(serde_json::to_value(response).expect("serializable TableRowView"))
        }
        "archive_row" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct ArchiveRowArgs {
                slug: TableSlug,
                row_id: RowId,
                #[serde(default)]
                hard: bool,
                #[serde(default)]
                force: bool,
            }
            let args: ArchiveRowArgs = body("archive_row", parsed.arguments)?;
            let response = service
                .archive_row(
                    raw_token,
                    &args.slug,
                    &args.row_id,
                    ArchiveRowQuery {
                        hard: args.hard,
                        force: args.force,
                    },
                )
                .await?;
            Ok(serde_json::to_value(response).expect("serializable ArchiveRowResponse"))
        }
        "query_tables" => {
            let spec: QuerySpec = body("query_tables", parsed.arguments)?;
            let response = service.query_tables(raw_token, spec).await?;
            Ok(serde_json::to_value(response).expect("serializable TableQueryResponse"))
        }
        "put_attachment" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct PutAttachmentArgs {
                content_base64: String,
                #[serde(default)]
                filename: Option<Line>,
                #[serde(default)]
                mime: Option<Line>,
            }
            let args: PutAttachmentArgs = body("put_attachment", parsed.arguments)?;
            use base64::Engine as _;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(args.content_base64.trim())
                .map_err(|error| {
                    McpCallFailure::InvalidParams(format!("`content_base64`: {error}"))
                })?;
            let response = service
                .put_attachment(
                    raw_token,
                    AttachmentParams {
                        filename: args.filename,
                        mime: args.mime,
                    },
                    None,
                    &bytes,
                )
                .await?;
            Ok(serde_json::to_value(response).expect("serializable AttachmentUploadResponse"))
        }
        "get_attachment" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct GetAttachmentArgs {
                sha256: String,
            }
            let args: GetAttachmentArgs = body("get_attachment", parsed.arguments)?;
            let (bytes, meta) = service.get_attachment(raw_token, &args.sha256).await?;
            use base64::Engine as _;
            let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
            Ok(json!({
                "meta": AttachmentUploadResponse::from(meta),
                "content_base64": encoded,
            }))
        }
        "ingest" => {
            let mut arguments = parsed.arguments;
            if let Some(fields) = arguments.as_object_mut() {
                fields
                    .entry("source_kind")
                    .or_insert_with(|| Value::String("mcp".to_owned()));
            }
            let request: IngestRequest = body("ingest", arguments)?;
            let job = service.ingest(raw_token, request).await?;
            Ok(serde_json::to_value(job).expect("serializable IngestJobView"))
        }
        "ingest_file" | "transcribe" => {
            let name = parsed.name.as_str();
            let mut arguments = parsed.arguments;
            let fields = arguments.as_object_mut().ok_or_else(|| {
                McpCallFailure::InvalidParams(format!("`{name}` takes an object"))
            })?;
            let content = match fields.remove("content_base64") {
                Some(Value::String(encoded)) => {
                    use base64::Engine as _;
                    base64::engine::general_purpose::STANDARD
                        .decode(encoded.trim())
                        .map_err(|error| {
                            McpCallFailure::InvalidParams(format!("`content_base64`: {error}"))
                        })?
                }
                _ => {
                    return Err(McpCallFailure::InvalidParams(
                        "`content_base64` holds the file, base64-encoded".to_owned(),
                    ));
                }
            };
            let media_type = match fields.remove("media_type") {
                Some(Value::String(media_type)) => Some(media_type),
                None | Some(Value::Null) => None,
                Some(_) => {
                    return Err(McpCallFailure::InvalidParams(
                        "`media_type` is a string".to_owned(),
                    ));
                }
            };
            if name == "transcribe" {
                let params: crate::service::TranscribeParams = body(name, arguments)?;
                let upload = crate::service::FileUpload {
                    file_name: params.file_name,
                    media_type,
                    bytes: content,
                };
                let response = service
                    .transcribe(raw_token, params.sensitive.unwrap_or(false), upload)
                    .await?;
                return Ok(serde_json::to_value(response).expect("serializable transcript"));
            }
            fields
                .entry("source_kind")
                .or_insert_with(|| Value::String("mcp".to_owned()));
            let params: crate::service::IngestFileParams = body(name, arguments)?;
            let upload = crate::service::FileUpload {
                file_name: params.file_name.clone(),
                media_type,
                bytes: content,
            };
            let response = service.ingest_file(raw_token, params, upload).await?;
            Ok(serde_json::to_value(response).expect("serializable file response"))
        }
        "ingest_jobs" => {
            let query: crate::api_types::IngestJobsQuery = body("ingest_jobs", parsed.arguments)?;
            let jobs = service.ingest_jobs(raw_token, query).await?;
            Ok(serde_json::to_value(jobs).expect("serializable IngestJobsResponse"))
        }
        "capture" => {
            let mut arguments = parsed.arguments;
            if let Some(fields) = arguments.as_object_mut() {
                fields
                    .entry("source_kind")
                    .or_insert_with(|| Value::String("mcp".to_owned()));
            }
            let request: CaptureRequest = body("capture", arguments)?;
            let changeset = service.capture(raw_token, request).await?;
            Ok(serde_json::to_value(changeset).expect("serializable ChangeSet"))
        }
        "list_changesets" => {
            let query: ListChangeSetsQuery = body("list_changesets", parsed.arguments)?;
            let response = service.list_changesets(raw_token, query).await?;
            Ok(serde_json::to_value(response).expect("serializable ListChangeSetsResponse"))
        }
        "get_changeset" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct GetChangeSetArgs {
                changeset_id: ChangeSetId,
            }
            let args: GetChangeSetArgs = body("get_changeset", parsed.arguments)?;
            let changeset = service.get_changeset(raw_token, &args.changeset_id).await?;
            Ok(serde_json::to_value(changeset).expect("serializable ChangeSet"))
        }
        "resolve_changeset" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct ResolveChangeSetArgs {
                changeset_id: ChangeSetId,
                answers: Vec<ClarificationResponse>,
            }
            let args: ResolveChangeSetArgs = body("resolve_changeset", parsed.arguments)?;
            let request =
                ResolveChangeSetRequest::try_from(crate::api_types::ResolveChangeSetFields {
                    answers: args.answers,
                })
                .map_err(McpCallFailure::InvalidParams)?;
            let changeset = service
                .resolve_changeset(raw_token, &args.changeset_id, request)
                .await?;
            Ok(serde_json::to_value(changeset).expect("serializable ChangeSet"))
        }
        "commit_changeset" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct CommitChangeSetArgs {
                changeset_id: ChangeSetId,
                #[serde(default)]
                edited_operations: Option<Vec<ChangeOp>>,
            }
            let args: CommitChangeSetArgs = body("commit_changeset", parsed.arguments)?;
            let changeset = service
                .commit_changeset(
                    raw_token,
                    &args.changeset_id,
                    CommitChangeSetRequest {
                        edited_operations: args.edited_operations,
                    },
                )
                .await?;
            Ok(serde_json::to_value(changeset).expect("serializable ChangeSet"))
        }
        "reject_changeset" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct RejectChangeSetArgs {
                changeset_id: ChangeSetId,
                #[serde(default)]
                reason: Option<Line>,
            }
            let args: RejectChangeSetArgs = body("reject_changeset", parsed.arguments)?;
            let changeset = service
                .reject_changeset(
                    raw_token,
                    &args.changeset_id,
                    RejectChangeSetRequest {
                        reason: args.reason,
                    },
                )
                .await?;
            Ok(serde_json::to_value(changeset).expect("serializable ChangeSet"))
        }
        "revert_changeset" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct RevertChangeSetArgs {
                changeset_id: ChangeSetId,
            }
            let args: RevertChangeSetArgs = body("revert_changeset", parsed.arguments)?;
            let changeset = service
                .revert_changeset(raw_token, &args.changeset_id)
                .await?;
            Ok(serde_json::to_value(changeset).expect("serializable ChangeSet"))
        }
        "ingest_job" | "cancel_ingest_job" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct JobArguments {
                job_id: String,
            }
            let args: JobArguments = body(&parsed.name, parsed.arguments)?;
            let job = if parsed.name == "ingest_job" {
                service.ingest_job(raw_token, &args.job_id).await?
            } else {
                service.cancel_ingest_job(raw_token, &args.job_id).await?
            };
            Ok(serde_json::to_value(job).expect("serializable IngestJobView"))
        }
        "graph" => {
            let options: GraphOptions = body("graph", parsed.arguments)?;
            let graph = service.knowledge_graph(raw_token, options).await?;
            Ok(serde_json::to_value(graph).expect("serializable GraphView"))
        }
        "converse" => {
            let request: ConverseRequest = body("converse", parsed.arguments)?;
            let response = Box::pin(service.converse(raw_token, request)).await?;
            Ok(serde_json::to_value(response).expect("serializable ConverseResponse"))
        }
        "whoami" => {
            let session = service.session(raw_token).await?;
            Ok(serde_json::to_value(session).expect("serializable SessionView"))
        }
        "reminder_settings" => {
            let changes_requested = parsed
                .arguments
                .as_object()
                .is_some_and(|fields| !fields.is_empty());
            let view = if changes_requested {
                let update: NotificationPreferenceUpdate =
                    body("reminder_settings", parsed.arguments)?;
                service
                    .update_notification_preferences(raw_token, update)
                    .await?
            } else {
                service.notification_preferences(raw_token).await?
            };
            Ok(serde_json::to_value(view).expect("serializable NotificationPreferenceView"))
        }
        "list_reminders" => {
            let args: RemindersQueryParams = body("list_reminders", parsed.arguments)?;
            let response = service.list_reminders(raw_token, args).await?;
            Ok(serde_json::to_value(response).expect("serializable ListRemindersResponse"))
        }
        "set_reminder" => {
            let request: SetReminderRequest = body("set_reminder", parsed.arguments)?;
            let view = service.set_reminder(raw_token, request).await?;
            Ok(serde_json::to_value(view).expect("serializable SetReminderView"))
        }
        "upcoming_reminders" => {
            let query: UpcomingQuery = body("upcoming_reminders", parsed.arguments)?;
            let response = service.upcoming_reminders(raw_token, query).await?;
            Ok(serde_json::to_value(response).expect("serializable UpcomingRemindersResponse"))
        }
        "cancel_reminder" | "finish_reminder" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct ReminderArguments {
                reminder_id: String,
            }
            let args: ReminderArguments = body(&parsed.name, parsed.arguments)?;
            let view = if parsed.name == "cancel_reminder" {
                service
                    .cancel_reminder(raw_token, &args.reminder_id)
                    .await?
            } else {
                service
                    .finish_reminder(raw_token, &args.reminder_id)
                    .await?
            };
            Ok(serde_json::to_value(view).expect("serializable SetReminderView"))
        }
        "snooze_reminder" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct SnoozeArguments {
                event_id: String,
                #[serde(default, rename = "in")]
                in_: Option<crate::api_types::WaitFor>,
            }
            let args: SnoozeArguments = body("snooze_reminder", parsed.arguments)?;
            let view = service
                .snooze_reminder(raw_token, &args.event_id, SnoozeRequest { in_: args.in_ })
                .await?;
            Ok(serde_json::to_value(view).expect("serializable SetReminderView"))
        }
        "reminder_done" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct DoneArguments {
                event_id: String,
            }
            let args: DoneArguments = body("reminder_done", parsed.arguments)?;
            let done_at = service.reminder_done(raw_token, &args.event_id).await?;
            Ok(json!({ "event_id": args.event_id, "done_at": done_at }))
        }
        "create_trigger" => {
            let request: CreateTriggerRequest = body("create_trigger", parsed.arguments)?;
            let trigger = service.create_trigger(raw_token, request).await?;
            Ok(serde_json::to_value(trigger).expect("serializable Trigger"))
        }
        "list_triggers" => {
            let query: ListTriggersQuery = body("list_triggers", parsed.arguments)?;
            let response = service.list_triggers(raw_token, query).await?;
            Ok(serde_json::to_value(response).expect("serializable ListTriggersResponse"))
        }
        "get_trigger" | "done_trigger" | "dismiss_trigger" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct TriggerIdArgs {
                trigger_id: TriggerId,
            }
            let args: TriggerIdArgs = body(&parsed.name, parsed.arguments)?;
            match parsed.name.as_str() {
                "get_trigger" => {
                    let view = service.get_trigger(raw_token, &args.trigger_id).await?;
                    Ok(serde_json::to_value(view).expect("serializable TriggerDetailView"))
                }
                "done_trigger" => {
                    let trigger = service.done_trigger(raw_token, &args.trigger_id).await?;
                    Ok(serde_json::to_value(trigger).expect("serializable Trigger"))
                }
                _ => {
                    let trigger = service.dismiss_trigger(raw_token, &args.trigger_id).await?;
                    Ok(serde_json::to_value(trigger).expect("serializable Trigger"))
                }
            }
        }
        "snooze_trigger" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct SnoozeTriggerArgs {
                trigger_id: TriggerId,
                #[serde(default)]
                until: Option<chrono::DateTime<chrono::Utc>>,
                #[serde(default, rename = "in")]
                in_: Option<crate::api_types::WaitFor>,
            }
            let args: SnoozeTriggerArgs = body("snooze_trigger", parsed.arguments)?;
            let request = SnoozeTriggerRequest::try_from(SnoozeTriggerFields {
                until: args.until,
                in_: args.in_,
            })
            .map_err(McpCallFailure::InvalidParams)?;
            let trigger = service
                .snooze_trigger(raw_token, &args.trigger_id, request)
                .await?;
            Ok(serde_json::to_value(trigger).expect("serializable Trigger"))
        }
        "get_briefing" => {
            let query: BriefingQuery = body("get_briefing", parsed.arguments)?;
            let report = service.get_briefing(raw_token, query).await?;
            Ok(serde_json::to_value(report).expect("serializable BriefingReport"))
        }
        "ask_world" => {
            let request: AskRequest = body("ask_world", parsed.arguments)?;
            let response = service.ask_world(raw_token, request).await?;
            Ok(serde_json::to_value(response).expect("serializable WorldAnalysisResponse"))
        }
        "analyze_world" => {
            let request: AnalyzeRequest = body("analyze_world", parsed.arguments)?;
            let response = service.analyze_world(raw_token, request).await?;
            Ok(serde_json::to_value(response).expect("serializable WorldAnalysisResponse"))
        }
        "export_obsidian" => {
            let options: ExportOptions = body("export_obsidian", parsed.arguments)?;
            let bundle = service.export_obsidian(raw_token, options).await?;
            Ok(serde_json::to_value(bundle).expect("serializable ObsidianExportBundle"))
        }
        "export_json" => {
            let options: ExportOptions = body("export_json", parsed.arguments)?;
            let snapshot = service.export_json(raw_token, options).await?;
            Ok(serde_json::to_value(snapshot).expect("serializable JsonExportSnapshot"))
        }
        "admin_overview" => {
            let overview = service.admin_overview(raw_token).await?;
            Ok(serde_json::to_value(overview).expect("serializable AdminOverview"))
        }
        "administer" => {
            let action: AdminAction = body("administer", parsed.arguments)?;
            let outcome = service.administer(raw_token, action).await?;
            Ok(serde_json::to_value(outcome).expect("serializable AdminOutcome"))
        }
        "provider_models" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct ProviderModelsArguments {
                provider: ProviderName,
            }
            let args: ProviderModelsArguments = body("provider_models", parsed.arguments)?;
            let models = service.provider_models(raw_token, &args.provider).await?;
            Ok(serde_json::to_value(models).expect("serializable ProviderModels"))
        }
        "admin_history" => {
            let args: HistoryQueryParams = body("admin_history", parsed.arguments)?;
            let history = service.admin_history(raw_token, args).await?;
            Ok(serde_json::to_value(history).expect("serializable HistoryPage"))
        }
        unknown => Err(McpCallFailure::UnknownTool(unknown.to_owned())),
    }
}

pub(crate) fn tool_definitions() -> Value {
    Value::Array(vec![
        json!({
            "name": "search",
            "description": "Search knowledge entries and entities with BM25, semantic, lifecycle, and staleness ranking.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search text (empty string lists by filters)." },
                    "entry_types": { "type": "array", "items": { "type": "string" } },
                    "is_entity": { "type": "boolean" },
                    "include_archived": { "type": "boolean", "default": false },
                    "as_of_date": { "type": "string", "format": "date" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500 },
                    "offset": { "type": "integer", "minimum": 0, "maximum": 10000 }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "create_entry",
            "description": "Create an entity or knowledge note in memory.turso with flexible JSON fields, aliases, and wikilinks.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "entry_type": { "type": "string" },
                    "title": { "type": "string" },
                    "slug": { "type": "string" },
                    "body": { "type": "string" },
                    "status": { "type": "string", "enum": ["active", "contested", "stale"] },
                    "sensitive": { "type": "boolean", "default": false },
                    "attribution": { "type": "string", "enum": ["stated-by-owner", "stated-by-other", "ai-inferred"] },
                    "author": { "type": "string" },
                    "stale_after": { "type": "string", "format": "date" },
                    "fields": { "type": "object" },
                    "sources": { "type": "array", "items": { "type": "string" } },
                    "aliases": { "type": "array", "items": { "type": "string" } },
                    "valid_from": { "type": "string", "format": "date" }
                },
                "required": ["entry_type", "title"]
            }
        }),
        json!({
            "name": "get_entry",
            "description": "Read an entry by its immutable `ent_<ulid>` id, including outgoing links and backlinks.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "entry_id": { "type": "string", "description": "Entry ID (`ent_<26-char-ulid>`)." }
                },
                "required": ["entry_id"]
            }
        }),
        json!({
            "name": "update_entry",
            "description": "Update an entry's metadata, fields_json (recording field history for tracked fields), aliases, status, or body.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "entry_id": { "type": "string" },
                    "slug": { "type": ["string", "null"] },
                    "entry_type": { "type": "string" },
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "status": { "type": "string", "enum": ["active", "contested", "stale", "archived"] },
                    "sensitive": { "type": "boolean" },
                    "attribution": { "type": "string", "enum": ["stated-by-owner", "stated-by-other", "ai-inferred"] },
                    "author": { "type": ["string", "null"] },
                    "stale_after": { "type": ["string", "null"], "format": "date" },
                    "fields": { "type": "object" },
                    "sources": { "type": "array", "items": { "type": "string" } },
                    "aliases": { "type": "array", "items": { "type": "string" } },
                    "valid_from": { "type": "string", "format": "date" }
                },
                "required": ["entry_id"]
            }
        }),
        json!({
            "name": "delete_entry",
            "description": "Archive an entry (default) or permanently hard-forget it (`hard: true`) with VACUUM.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "entry_id": { "type": "string" },
                    "hard": { "type": "boolean", "default": false }
                },
                "required": ["entry_id"]
            }
        }),
        json!({
            "name": "resolve_entity",
            "description": "Resolve an entity mention or name against identifiable entities (`exact`, `ambiguous`, or `not_found`).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "entry_type": { "type": "string" }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "merge_entities",
            "description": "Atomically merge source entity into target entity: aliases, fields, links, bodies, and history.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "source_id": { "type": "string" },
                    "target_id": { "type": "string" },
                    "merged_body": { "type": "string" }
                },
                "required": ["source_id", "target_id"]
            }
        }),
        json!({
            "name": "entity_history",
            "description": "Read temporal field history for an entry, optionally filtered by `field` and `as_of` date.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "entry_id": { "type": "string" },
                    "field": { "type": "string" },
                    "as_of": { "type": "string", "format": "date" }
                },
                "required": ["entry_id"]
            }
        }),
        json!({
            "name": "entity_dossier",
            "description": "Read a complete entity dossier: profile, field history, backlinked notes, and active relational table slices.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "entry_id": { "type": "string" }
                },
                "required": ["entry_id"]
            }
        }),
        json!({
            "name": "list_tables",
            "description": "List user-defined relational tables in `memory.turso`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_archived": { "type": "boolean", "default": false }
                }
            }
        }),
        json!({
            "name": "create_table",
            "description": "Create a typed relational table `tbl_<slug>` in `memory.turso`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "slug": { "type": "string" },
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "sensitive": { "type": "boolean", "default": false },
                    "review_policy": { "type": "string", "enum": ["auto_apply", "pending_review"], "default": "pending_review" },
                    "columns": { "type": "array", "items": { "type": "object" } }
                },
                "required": ["slug", "title", "columns"]
            }
        }),
        json!({
            "name": "get_table",
            "description": "Read a relational table schema by slug.",
            "inputSchema": {
                "type": "object",
                "properties": { "slug": { "type": "string" } },
                "required": ["slug"]
            }
        }),
        json!({
            "name": "alter_table",
            "description": "Alter a relational table schema (add/rename/deprecate/drop columns or update metadata).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "slug": { "type": "string" },
                    "ops": { "type": "array", "items": { "type": "object" } }
                },
                "required": ["slug", "ops"]
            }
        }),
        json!({
            "name": "archive_table",
            "description": "Soft-archive a relational table by slug.",
            "inputSchema": {
                "type": "object",
                "properties": { "slug": { "type": "string" } },
                "required": ["slug"]
            }
        }),
        json!({
            "name": "insert_row",
            "description": "Insert a validated row into a relational table, updating `table_refs` atomically.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "slug": { "type": "string" },
                    "cells": { "type": "object" },
                    "source": { "type": "string" }
                },
                "required": ["slug", "cells"]
            }
        }),
        json!({
            "name": "get_row",
            "description": "Fetch a single row from a relational table by `row_id`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "slug": { "type": "string" },
                    "row_id": { "type": "string" }
                },
                "required": ["slug", "row_id"]
            }
        }),
        json!({
            "name": "update_row",
            "description": "Update cells or source of an active table row, updating `table_refs` atomically.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "slug": { "type": "string" },
                    "row_id": { "type": "string" },
                    "cells": { "type": "object" },
                    "source": { "type": ["string", "null"] }
                },
                "required": ["slug", "row_id"]
            }
        }),
        json!({
            "name": "archive_row",
            "description": "Soft-archive a table row (default) or hard-delete (`hard: true`, checked against `table_refs` unless `force: true`).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "slug": { "type": "string" },
                    "row_id": { "type": "string" },
                    "hard": { "type": "boolean", "default": false },
                    "force": { "type": "boolean", "default": false }
                },
                "required": ["slug", "row_id"]
            }
        }),
        json!({
            "name": "query_tables",
            "description": "Run a typed `QuerySpec` (filters, joins, AsOfDate, group_by, aggregations, order_by, limit <= 500).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "from": { "type": "string" },
                    "joins": { "type": "array", "items": { "type": "object" } },
                    "filters": { "type": "array", "items": { "type": "object" } },
                    "group_by": { "type": "array", "items": { "type": "object" } },
                    "select": { "type": "array", "items": { "type": "object" } },
                    "order_by": { "type": "array", "items": { "type": "object" } },
                    "include_archived": { "type": "boolean", "default": false },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500 },
                    "offset": { "type": "integer", "minimum": 0 }
                },
                "required": ["from"]
            }
        }),
        json!({
            "name": "put_attachment",
            "description": "Store a binary attachment in content-addressed storage and return its `attachment:<sha256>` ref.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "content_base64": { "type": "string" },
                    "filename": { "type": "string" },
                    "mime": { "type": "string" }
                },
                "required": ["content_base64"]
            }
        }),
        json!({
            "name": "get_attachment",
            "description": "Retrieve a stored binary attachment and metadata by its 64-char SHA-256 hex digest.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "sha256": { "type": "string" }
                },
                "required": ["sha256"]
            }
        }),
        json!({
            "name": "capture",
            "description": "Route raw text/transcripts through the Capture Pipeline into an atomic ChangeSet (needs_clarification, pending_review, or auto-applied).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "content": { "type": "string" },
                    "source_reference": { "type": "string" },
                    "source_kind": { "type": "string" },
                    "format": { "type": "string", "enum": ["text", "markdown", "chat-json"], "default": "text" },
                    "attachment_refs": { "type": "array", "items": { "type": "string" } },
                    "captured_at": { "type": "string", "format": "date-time" },
                    "owner_names": { "type": "array", "items": { "type": "string" } },
                    "sensitive": { "type": "boolean", "default": false }
                },
                "required": ["content", "source_reference"]
            }
        }),
        json!({
            "name": "list_changesets",
            "description": "List ChangeSets, newest first, optionally filtered by status.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "status": { "type": "string", "enum": ["needs_clarification", "pending_review", "applied", "reverted", "rejected"] },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500 },
                    "offset": { "type": "integer", "minimum": 0, "maximum": 10000 }
                }
            }
        }),
        json!({
            "name": "get_changeset",
            "description": "Fetch a single ChangeSet by its `chg_<ulid>` id.",
            "inputSchema": {
                "type": "object",
                "properties": { "changeset_id": { "type": "string" } },
                "required": ["changeset_id"]
            }
        }),
        json!({
            "name": "resolve_changeset",
            "description": "Provide answers to a ChangeSet's clarification questions and re-validate operations.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "changeset_id": { "type": "string" },
                    "answers": { "type": "array", "items": { "type": "object" } }
                },
                "required": ["changeset_id", "answers"]
            }
        }),
        json!({
            "name": "commit_changeset",
            "description": "Atomically execute all operations of a pending_review ChangeSet in one SQLite transaction and record its undo log.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "changeset_id": { "type": "string" },
                    "edited_operations": { "type": "array", "items": { "type": "object" } }
                },
                "required": ["changeset_id"]
            }
        }),
        json!({
            "name": "reject_changeset",
            "description": "Reject a pending_review or needs_clarification ChangeSet without applying changes.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "changeset_id": { "type": "string" },
                    "reason": { "type": "string" }
                },
                "required": ["changeset_id"]
            }
        }),
        json!({
            "name": "revert_changeset",
            "description": "Atomically revert an applied ChangeSet using its undo log (returns conflict if modified since apply).",
            "inputSchema": {
                "type": "object",
                "properties": { "changeset_id": { "type": "string" } },
                "required": ["changeset_id"]
            }
        }),
        json!({
            "name": "ingest_jobs",
            "description": "List ingest jobs, newest first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500 },
                    "offset": { "type": "integer", "minimum": 0, "maximum": 10000 }
                }
            }
        }),
        json!({
            "name": "ingest_job",
            "description": "Read one ingest job by `job_id`.",
            "inputSchema": {
                "type": "object",
                "properties": { "job_id": { "type": "string" } },
                "required": ["job_id"]
            }
        }),
        json!({
            "name": "cancel_ingest_job",
            "description": "Cancel a queued ingest job.",
            "inputSchema": {
                "type": "object",
                "properties": { "job_id": { "type": "string" } },
                "required": ["job_id"]
            }
        }),
        json!({
            "name": "ingest",
            "description": "Queue raw material for extraction.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "content": { "type": "string" },
                    "source_reference": { "type": "string" },
                    "source_kind": { "type": "string" },
                    "format": { "type": "string", "enum": ["text", "markdown", "chat-json"], "default": "text" },
                    "captured_at": { "type": "string", "format": "date-time" },
                    "owner_names": { "type": "array", "items": { "type": "string" } },
                    "force": { "type": "boolean", "default": false }
                },
                "required": ["content", "source_reference"]
            }
        }),
        json!({
            "name": "ingest_file",
            "description": "Queue a file for extraction.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file_name": { "type": "string" },
                    "content_base64": { "type": "string" },
                    "media_type": { "type": "string" },
                    "source_kind": { "type": "string" },
                    "source_reference": { "type": "string" },
                    "captured_at": { "type": "string", "format": "date-time" },
                    "force": { "type": "boolean", "default": false },
                    "sensitive": { "type": "boolean", "default": false }
                },
                "required": ["file_name", "content_base64"]
            }
        }),
        json!({
            "name": "transcribe",
            "description": "Transcribe an audio file using the `transcribe` model route.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file_name": { "type": "string" },
                    "content_base64": { "type": "string" },
                    "media_type": { "type": "string" },
                    "sensitive": { "type": "boolean", "default": false }
                },
                "required": ["file_name", "content_base64"]
            }
        }),
        json!({
            "name": "graph",
            "description": "The knowledge graph: entries and their wikilinks directly from `memory.turso`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_archived": { "type": "boolean", "default": false }
                }
            }
        }),
        json!({
            "name": "converse",
            "description": "Talk with Mnemosyne's own assistant.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "messages": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "role": { "type": "string", "enum": ["user", "assistant"] },
                                "text": { "type": "string" }
                            },
                            "required": ["role", "text"]
                        }
                    }
                },
                "required": ["messages"]
            }
        }),
        json!({
            "name": "whoami",
            "description": "Check the token and what entry types and reminder channels the server offers.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "reminder_settings",
            "description": "Read or update reminder delivery settings.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "enabled": { "type": "boolean" },
                    "channels": { "type": "array", "items": { "type": "string" } },
                    "lead_days": { "type": "array", "items": { "type": "integer", "minimum": 1 } },
                    "remind_on_due_date": { "type": "boolean" },
                    "overdue_repeat_days": { "type": "integer", "minimum": 0 },
                    "overdue_horizon_days": { "type": "integer", "minimum": 0 },
                    "deliver_at": { "type": "string" },
                    "timezone": { "type": "string" }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "list_reminders",
            "description": "List sent reminders, newest first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500 },
                    "offset": { "type": "integer", "minimum": 0, "maximum": 10000 }
                }
            }
        }),
        json!({
            "name": "set_reminder",
            "description": "Set a reminder (`in`, `at`, `cron`, or `due`).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "message": { "type": "string" },
                    "in": { "type": "string" },
                    "at": { "type": "string" },
                    "cron": { "type": "string" },
                    "due": { "type": "string", "format": "date" },
                    "timezone": { "type": "string" },
                    "link": { "type": "string" },
                    "channels": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["message"]
            }
        }),
        json!({
            "name": "upcoming_reminders",
            "description": "Upcoming reminders and open deadlines.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "link": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500 },
                    "offset": { "type": "integer", "minimum": 0, "maximum": 10000 }
                }
            }
        }),
        json!({
            "name": "cancel_reminder",
            "description": "Cancel a reminder by `reminder_id`.",
            "inputSchema": {
                "type": "object",
                "properties": { "reminder_id": { "type": "string" } },
                "required": ["reminder_id"]
            }
        }),
        json!({
            "name": "finish_reminder",
            "description": "Mark a reminder done for good by `reminder_id`.",
            "inputSchema": {
                "type": "object",
                "properties": { "reminder_id": { "type": "string" } },
                "required": ["reminder_id"]
            }
        }),
        json!({
            "name": "snooze_reminder",
            "description": "Snooze a sent reminder by `event_id`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "event_id": { "type": "string" },
                    "in": { "type": "string" }
                },
                "required": ["event_id"]
            }
        }),
        json!({
            "name": "reminder_done",
            "description": "Mark a sent reminder done by `event_id`.",
            "inputSchema": {
                "type": "object",
                "properties": { "event_id": { "type": "string" } },
                "required": ["event_id"]
            }
        }),
        json!({
            "name": "create_trigger",
            "description": "Create a unified trigger (`once`, `cron`, `deadline`, `data_date_relative`, `data_threshold`, `drift`, or `context`).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "condition": { "type": "object" },
                    "delivery_mode": { "type": "string", "enum": ["push", "digest", "pull_only"] },
                    "linked_entities": { "type": "array", "items": { "type": "string" } },
                    "linked_row": { "type": "object" },
                    "context_entity_id": { "type": "string" },
                    "channels": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["title", "condition"]
            }
        }),
        json!({
            "name": "list_triggers",
            "description": "List unified triggers, optionally filtered by state, condition_kind, or context_entity_id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "state": { "type": "string", "enum": ["armed", "fired", "snoozed", "done", "dismissed"] },
                    "condition_kind": { "type": "string", "enum": ["once", "cron", "deadline", "data_date_relative", "data_threshold", "drift", "context"] },
                    "context_entity_id": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500 },
                    "offset": { "type": "integer", "minimum": 0, "maximum": 10000 }
                }
            }
        }),
        json!({
            "name": "get_trigger",
            "description": "Get a unified trigger by `trg_<ulid>` along with its attention events and delivery attempts.",
            "inputSchema": {
                "type": "object",
                "properties": { "trigger_id": { "type": "string" } },
                "required": ["trigger_id"]
            }
        }),
        json!({
            "name": "done_trigger",
            "description": "Mark a unified trigger done (`trg_<ulid>`).",
            "inputSchema": {
                "type": "object",
                "properties": { "trigger_id": { "type": "string" } },
                "required": ["trigger_id"]
            }
        }),
        json!({
            "name": "snooze_trigger",
            "description": "Snooze a unified trigger until `until` (RFC3339) or for `in` (e.g. `10m`, `2d`).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "trigger_id": { "type": "string" },
                    "until": { "type": "string", "format": "date-time" },
                    "in": { "type": "string" }
                },
                "required": ["trigger_id"]
            }
        }),
        json!({
            "name": "dismiss_trigger",
            "description": "Dismiss a unified trigger (`trg_<ulid>`).",
            "inputSchema": {
                "type": "object",
                "properties": { "trigger_id": { "type": "string" } },
                "required": ["trigger_id"]
            }
        }),
        json!({
            "name": "get_briefing",
            "description": "Get an attention briefing: due/overdue push & digest triggers, context pull-only triggers, drift warnings, and stale entries.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "entity_id": { "type": "string" },
                    "scope": { "type": "string", "enum": ["today", "week", "context"], "default": "today" }
                }
            }
        }),
        json!({
            "name": "ask_world",
            "description": "Ask a natural-language question over relational tables, entity dossiers, briefings, and hybrid search with cited results and `allow_sensitive` routing for sensitive data.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "question": { "type": "string" },
                    "allow_raw_fallback": { "type": "boolean", "default": false },
                    "as_of": { "type": "string", "format": "date" },
                    "sensitive": { "type": "boolean", "default": false }
                },
                "required": ["question"]
            }
        }),
        json!({
            "name": "analyze_world",
            "description": "Run a deterministic analysis preset (`entity_dossier_brief`, `budget_vs_actual`, or `self_patterns`) with cited synthesis and `allow_sensitive` routing for sensitive data.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "preset": {
                        "type": "string",
                        "enum": ["entity_dossier_brief", "budget_vs_actual", "self_patterns"]
                    },
                    "allow_raw_fallback": { "type": "boolean", "default": false }
                },
                "required": ["preset"],
                "additionalProperties": true
            }
        }),
        json!({
            "name": "export_obsidian",
            "description": "Export memory.turso into an in-memory bundle of OKF Markdown files (entries/<folder>/<slug>.md with rewritten [[Human Title]] wikilinks and related table summaries) and RFC-4180 CSV files (tables/<slug>.csv).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_archived": { "type": "boolean", "default": false }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "export_json",
            "description": "Export a full canonical JSON snapshot of memory.turso (entries, table_schemas, tables rows, triggers, and changesets).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_archived": { "type": "boolean", "default": false }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "admin_overview",
            "description": "The configuration in force, stored secret names, and admin catalog.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "administer",
            "description": "Update server configuration dynamically.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["put_model_provider", "remove_model_provider", "route_task", "put_channel", "remove_channel", "set_reminder_schedule", "set_ingest_settings", "set_owner_names", "set_instructions", "put_entry_type", "remove_entry_type"]
                    }
                },
                "required": ["action"],
                "additionalProperties": true
            }
        }),
        json!({
            "name": "provider_models",
            "description": "List models offered by a configured provider.",
            "inputSchema": {
                "type": "object",
                "properties": { "provider": { "type": "string" } },
                "required": ["provider"]
            }
        }),
        json!({
            "name": "admin_history",
            "description": "Configuration revisions, newest first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500 },
                    "offset": { "type": "integer", "minimum": 0, "maximum": 10000 }
                }
            }
        }),
    ])
}
