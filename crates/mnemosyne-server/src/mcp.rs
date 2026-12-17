use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use chrono::NaiveDate;
use mnemosyne_core::{EntryTypeName, ProviderName};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::admin::{AdminAction, HistoryQueryParams};
use crate::api_types::{
    CompleteCommitmentRequest, ConverseRequest, DEFAULT_PAGE_SIZE, IngestRequest,
    ListCommitmentsOptions, MergeDraftRequest, NotificationPreferenceUpdate, PageQuery,
    RemindersQueryParams, ReviewInboxRequest, SearchRequest, SetReminderRequest, SnoozeRequest,
    UpdateEntryRequest, WriteInboxRequest,
};
use crate::error::ServerError;
use crate::graph::GraphOptions;
use crate::paging::{Page, PageOffset, PageSize};
use crate::rest::extract_bearer_token;
use crate::service::MnemosyneService;
use mnemosyne_store::EntryPath;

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
    // Authenticate at the HTTP gateway boundary so a missing or wrong token
    // always receives HTTP 401.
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

    // JSON-RPC notifications omit `id` and expect no reply body.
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
    include_inbox: bool,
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
struct McpReadArgs {
    path: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct McpListCommitmentsArgs {
    #[serde(default)]
    include_inbox: bool,
    #[serde(default)]
    include_archived: bool,
    #[serde(default)]
    include_completed: bool,
    #[serde(default)]
    limit: Option<PageSize>,
    #[serde(default)]
    offset: Option<PageOffset>,
}

/// Parses a tool's arguments as the REST body type, so MCP and REST accept
/// and refuse exactly the same requests.
/// Takes the entry `path` out of a tool's arguments.
fn take_path(tool: &str, arguments: &mut Value) -> Result<EntryPath, McpCallFailure> {
    let raw = arguments
        .as_object_mut()
        .and_then(|fields| fields.remove("path"))
        .and_then(|path| path.as_str().map(str::to_owned))
        .ok_or_else(|| McpCallFailure::InvalidParams(format!("`{tool}` needs a `path`")))?;
    EntryPath::new(&raw).map_err(|error| McpCallFailure::InvalidParams(format!("`path`: {error}")))
}

/// Runs one tool for the assistant; a failure is a message it can read.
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
            let args: McpSearchArgs =
                serde_json::from_value(parsed.arguments).map_err(|error| {
                    McpCallFailure::InvalidParams(format!("invalid `search` arguments: {error}"))
                })?;
            let response = service
                .search(
                    raw_token,
                    SearchRequest {
                        query: args.query,
                        entry_types: args.entry_types,
                        include_inbox: args.include_inbox,
                        include_archived: args.include_archived,
                        as_of_date: args.as_of_date,
                        limit: args.limit,
                        offset: args.offset,
                    },
                )
                .await?;
            Ok(serde_json::to_value(response).expect("serializable SearchResponse"))
        }
        "read" => {
            let args: McpReadArgs = serde_json::from_value(parsed.arguments).map_err(|error| {
                McpCallFailure::InvalidParams(format!("invalid `read` arguments: {error}"))
            })?;
            let response = service.read_entry(raw_token, &args.path).await?;
            Ok(serde_json::to_value(response).expect("serializable EntryView"))
        }
        "update_entry" => {
            let mut arguments = parsed.arguments;
            let path = take_path("update_entry", &mut arguments)?;
            // The entry is `path`; where it moves to is `new_path`.
            if let Some(fields) = arguments.as_object_mut()
                && let Some(new_path) = fields.remove("new_path")
            {
                fields.insert("path".to_owned(), new_path);
            }
            let request: UpdateEntryRequest = body("update_entry", arguments)?;
            let response = service.update_entry(raw_token, path, request).await?;
            Ok(serde_json::to_value(response).expect("serializable UpdateEntryResponse"))
        }
        "delete_entry" => {
            let args: McpReadArgs = body("delete_entry", parsed.arguments)?;
            let path = EntryPath::new(&args.path)
                .map_err(|error| McpCallFailure::InvalidParams(format!("`path`: {error}")))?;
            let response = service.delete_entry(raw_token, path).await?;
            Ok(serde_json::to_value(response).expect("serializable DeleteEntryResponse"))
        }
        "remember" => {
            // What an agent writes is its inference unless it says otherwise.
            let mut arguments = parsed.arguments;
            if let Some(fields) = arguments.as_object_mut() {
                fields
                    .entry("attribution")
                    .or_insert_with(|| Value::String("ai-inferred".to_owned()));
            }
            let request: WriteInboxRequest = body("remember", arguments)?;
            let response = service.write_inbox(raw_token, request).await?;
            Ok(serde_json::to_value(response).expect("serializable WriteInboxResponse"))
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
                let response = service.transcribe(raw_token, upload).await?;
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
            let query: crate::api_types::IngestJobsQuery = serde_json::from_value(parsed.arguments)
                .map_err(|error| {
                    McpCallFailure::InvalidParams(format!(
                        "invalid `ingest_jobs` arguments: {error}"
                    ))
                })?;
            let jobs = service.ingest_jobs(raw_token, query).await?;
            Ok(serde_json::to_value(jobs).expect("serializable IngestJobsResponse"))
        }
        "ingest_job" | "cancel_ingest_job" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct JobArguments {
                job_id: String,
            }
            let args: JobArguments = serde_json::from_value(parsed.arguments).map_err(|error| {
                McpCallFailure::InvalidParams(format!(
                    "invalid `{}` arguments: {error}",
                    parsed.name
                ))
            })?;
            let job = if parsed.name == "ingest_job" {
                service.ingest_job(raw_token, &args.job_id).await?
            } else {
                service.cancel_ingest_job(raw_token, &args.job_id).await?
            };
            Ok(serde_json::to_value(job).expect("serializable IngestJobView"))
        }
        "list_commitments" => {
            let args: McpListCommitmentsArgs =
                serde_json::from_value(parsed.arguments).map_err(|error| {
                    McpCallFailure::InvalidParams(format!(
                        "invalid `list_commitments` arguments: {error}"
                    ))
                })?;
            let response = service
                .list_commitments(
                    raw_token,
                    ListCommitmentsOptions {
                        include_inbox: args.include_inbox,
                        include_archived: args.include_archived,
                        include_completed: args.include_completed,
                        page: Page::new(args.offset, args.limit, DEFAULT_PAGE_SIZE),
                    },
                )
                .await?;
            Ok(serde_json::to_value(response).expect("serializable ListCommitmentsResponse"))
        }
        "graph" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct GraphArguments {
                #[serde(default)]
                include_inbox: bool,
                #[serde(default)]
                include_archived: bool,
            }
            let args: GraphArguments =
                serde_json::from_value(parsed.arguments).map_err(|error| {
                    McpCallFailure::InvalidParams(format!("invalid `graph` arguments: {error}"))
                })?;
            let graph = service
                .knowledge_graph(
                    raw_token,
                    GraphOptions {
                        include_inbox: args.include_inbox,
                        include_archived: args.include_archived,
                    },
                )
                .await?;
            Ok(serde_json::to_value(graph).expect("serializable GraphView"))
        }
        "complete_commitment" => {
            let request: CompleteCommitmentRequest = body("complete_commitment", parsed.arguments)?;
            let response = service.complete_commitment(raw_token, request).await?;
            Ok(serde_json::to_value(response).expect("serializable CompleteCommitmentResponse"))
        }
        "review_inbox" => {
            // `action: list` lists; any other action is a review decision,
            // parsed exactly as REST parses it.
            let mut arguments = parsed.arguments;
            let action = arguments
                .as_object_mut()
                .and_then(|fields| fields.remove("action"))
                .and_then(|action| action.as_str().map(str::to_owned))
                .ok_or_else(|| {
                    McpCallFailure::InvalidParams("`review_inbox` needs an `action`".to_owned())
                })?;
            if action == "list" {
                let page: PageQuery = body("review_inbox", arguments)?;
                let response = service.list_inbox(raw_token, page).await?;
                return Ok(serde_json::to_value(response).expect("serializable ListInboxResponse"));
            }
            if action == "draft_merge" {
                let request: MergeDraftRequest = body("review_inbox", arguments)?;
                let response = service.draft_merge(raw_token, request).await?;
                return Ok(serde_json::to_value(response).expect("serializable MergeDraftResponse"));
            }
            if let Some(fields) = arguments.as_object_mut() {
                fields.insert("decision".to_owned(), Value::String(action));
            }
            let request: ReviewInboxRequest = body("review_inbox", arguments)?;
            let response = service.review_inbox(raw_token, request).await?;
            Ok(serde_json::to_value(response).expect("serializable ReviewInboxResponse"))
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
                let update: NotificationPreferenceUpdate = serde_json::from_value(parsed.arguments)
                    .map_err(|error| {
                        McpCallFailure::InvalidParams(format!(
                            "invalid `reminder_settings` arguments: {error}"
                        ))
                    })?;
                service
                    .update_notification_preferences(raw_token, update)
                    .await?
            } else {
                service.notification_preferences(raw_token).await?
            };
            Ok(serde_json::to_value(view).expect("serializable NotificationPreferenceView"))
        }
        "list_reminders" => {
            let args: RemindersQueryParams =
                serde_json::from_value(parsed.arguments).map_err(|error| {
                    McpCallFailure::InvalidParams(format!(
                        "invalid `list_reminders` arguments: {error}"
                    ))
                })?;
            let response = service.list_reminders(raw_token, args).await?;
            Ok(serde_json::to_value(response).expect("serializable ListRemindersResponse"))
        }
        "set_reminder" => {
            let request: SetReminderRequest =
                serde_json::from_value(parsed.arguments).map_err(|error| {
                    McpCallFailure::InvalidParams(format!(
                        "invalid `set_reminder` arguments: {error}"
                    ))
                })?;
            let view = service.set_reminder(raw_token, request).await?;
            Ok(serde_json::to_value(view).expect("serializable SetReminderView"))
        }
        "upcoming_reminders" => {
            let page: PageQuery = serde_json::from_value(parsed.arguments).map_err(|error| {
                McpCallFailure::InvalidParams(format!(
                    "invalid `upcoming_reminders` arguments: {error}"
                ))
            })?;
            let response = service.upcoming_reminders(raw_token, page).await?;
            Ok(serde_json::to_value(response).expect("serializable UpcomingRemindersResponse"))
        }
        "cancel_reminder" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct CancelArguments {
                reminder_id: String,
            }
            let args: CancelArguments =
                serde_json::from_value(parsed.arguments).map_err(|error| {
                    McpCallFailure::InvalidParams(format!(
                        "invalid `cancel_reminder` arguments: {error}"
                    ))
                })?;
            let view = service
                .cancel_reminder(raw_token, &args.reminder_id)
                .await?;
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
            let args: SnoozeArguments =
                serde_json::from_value(parsed.arguments).map_err(|error| {
                    McpCallFailure::InvalidParams(format!(
                        "invalid `snooze_reminder` arguments: {error}"
                    ))
                })?;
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
            let args: DoneArguments =
                serde_json::from_value(parsed.arguments).map_err(|error| {
                    McpCallFailure::InvalidParams(format!(
                        "invalid `reminder_done` arguments: {error}"
                    ))
                })?;
            let done_at = service.reminder_done(raw_token, &args.event_id).await?;
            Ok(json!({ "event_id": args.event_id, "done_at": done_at }))
        }
        "admin_overview" => {
            let overview = service.admin_overview(raw_token).await?;
            Ok(serde_json::to_value(overview).expect("serializable AdminOverview"))
        }
        "administer" => {
            let action: AdminAction =
                serde_json::from_value(parsed.arguments).map_err(|error| {
                    McpCallFailure::InvalidParams(format!(
                        "invalid `administer` arguments: {error}"
                    ))
                })?;
            let outcome = service.administer(raw_token, action).await?;
            Ok(serde_json::to_value(outcome).expect("serializable AdminOutcome"))
        }
        "provider_models" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct ProviderModelsArguments {
                provider: ProviderName,
            }
            let args: ProviderModelsArguments =
                serde_json::from_value(parsed.arguments).map_err(|error| {
                    McpCallFailure::InvalidParams(format!(
                        "invalid `provider_models` arguments: {error}"
                    ))
                })?;
            let models = service.provider_models(raw_token, &args.provider).await?;
            Ok(serde_json::to_value(models).expect("serializable ProviderModels"))
        }
        "admin_history" => {
            let args: HistoryQueryParams =
                serde_json::from_value(parsed.arguments).map_err(|error| {
                    McpCallFailure::InvalidParams(format!(
                        "invalid `admin_history` arguments: {error}"
                    ))
                })?;
            let history = service.admin_history(raw_token, args).await?;
            Ok(serde_json::to_value(history).expect("serializable HistoryPage"))
        }
        unknown => Err(McpCallFailure::UnknownTool(unknown.to_owned())),
    }
}

pub(crate) fn tool_definitions() -> Value {
    json!([
        {
            "name": "search",
            "description": "Search reviewed knowledge entries with BM25, semantic, lifecycle, and staleness ranking.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search text (empty string lists by type filter)." },
                    "entry_types": { "type": "array", "items": { "type": "string" }, "description": "Filter by OKF entry `type` values." },
                    "include_inbox": { "type": "boolean", "default": false },
                    "include_archived": { "type": "boolean", "default": false },
                    "as_of_date": { "type": "string", "format": "date", "description": "Rank staleness as of this `YYYY-MM-DD` (default: today)." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500, "description": "Page size." },
                    "offset": { "type": "integer", "minimum": 0, "maximum": 10000, "description": "Where the page starts; answers carry `page.next_offset` while more follow." }
                },
                "required": ["query"]
            }
        },
        {
            "name": "read",
            "description": "Read an OKF entry (or `index.md`) and its outgoing wikilinks and incoming backlinks.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Markdown entry path in the vault (e.g. `people/sam.md` or `index.md`)." }
                },
                "required": ["path"]
            }
        },
        {
            "name": "update_entry",
            "description": "Change an existing entry (not an inbox proposal; review those): any field, its status, or its path. Fields left out stay; `null` removes an optional one. A new `path` renames or moves the entry, rewriting every link and path reference to it, and its reminders follow. Status `archived` moves it under `archive/`; `active` brings it back. One commit.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "The entry to change, e.g. `people/sam.md`." },
                    "new_path": { "type": "string", "description": "Rename or move the entry to this path (e.g. `people/sam-smith.md`)." },
                    "title": { "type": ["string", "null"] },
                    "entry_type": { "type": "string", "description": "An entry type the server offers (`whoami`)." },
                    "body": { "type": "string", "description": "The whole new Markdown body (supports `[[wikilinks]]`)." },
                    "status": { "type": "string", "enum": ["active", "contested", "stale", "archived"] },
                    "stale_after": { "type": ["string", "null"], "format": "date" },
                    "due": { "type": ["string", "null"], "format": "date", "description": "Types with due dates only." },
                    "remind": { "type": ["string", "null"], "description": "A cron line (`0 9 * * SAT`); types with schedules only." },
                    "remind_until": { "type": ["string", "null"], "format": "date" },
                    "attribution": { "type": ["string", "null"], "enum": ["stated-by-owner", "stated-by-other", "ai-inferred", null] },
                    "author": { "type": ["string", "null"] },
                    "sources": { "type": "array", "items": { "type": "string" }, "description": "Replaces the sources." },
                    "extra": { "type": "object", "description": "Fields of your own (lowercase names): a value sets one, `null` removes it." }
                },
                "required": ["path"]
            }
        },
        {
            "name": "delete_entry",
            "description": "Delete an entry in one commit (git history keeps it). Links to it are left as they are and now lead nowhere; the answer lists the entries that have them.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "The entry to delete, e.g. `people/sam.md`." }
                },
                "required": ["path"]
            }
        },
        {
            "name": "remember",
            "description": "Propose a new memory entry into the review inbox with provenance and claim attribution. Exact and near-duplicates of existing entries are reported instead of saved (`outcome: duplicate`); the entry is saved at once, and the chat model then compares it with related entries in the background, marking contradictions and refinements for the reviewer (`conflict_check_pending`).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "entry_type": { "type": "string", "description": "An entry type the server offers; `whoami` lists them (entry_types)." },
                    "title": { "type": "string", "description": "Short entry title." },
                    "body": { "type": "string", "description": "Markdown body (supports `[[wikilinks]]`)." },
                    "attribution": {
                        "type": "string",
                        "enum": ["stated-by-owner", "stated-by-other", "ai-inferred"],
                        "description": "How the claim originated."
                    },
                    "sources": { "type": "array", "items": { "type": "string" }, "description": "Source identifiers or quotes." },
                    "target_path": { "type": "string", "description": "Optional destination path once promoted out of `inbox/`." },
                    "stale_after": { "type": "string", "format": "date", "description": "Optional `YYYY-MM-DD` review date." },
                    "due": { "type": "string", "format": "date", "description": "Optional `YYYY-MM-DD` due date; only for entry types with due dates (see `whoami`)." },
                    "extra": { "type": "object", "description": "Fields of your own (lowercase names); fields the service sets, such as status or due, cannot be set here." }
                },
                "required": ["entry_type", "title", "body"]
            }
        },
        {
            "name": "ingest_jobs",
            "description": "Your ingest jobs, newest first: state (queued, running, done, failed, cancelled), progress in parts, and, when done, the report.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500 },
                    "offset": { "type": "integer", "minimum": 0, "maximum": 10000 }
                }
            }
        },
        {
            "name": "ingest_job",
            "description": "One ingest job by `job_id`: its state, progress, and the report or error.",
            "inputSchema": {
                "type": "object",
                "properties": { "job_id": { "type": "string" } },
                "required": ["job_id"]
            }
        },
        {
            "name": "cancel_ingest_job",
            "description": "Cancel a queued ingest job, or stop a running one after its current part.",
            "inputSchema": {
                "type": "object",
                "properties": { "job_id": { "type": "string" } },
                "required": ["job_id"]
            }
        },
        {
            "name": "ingest",
            "description": "Queue raw material (notes, a document, a chat transcript) for extraction into the review inbox, and return at once with a job (`job_id`, `state`). A worker extracts it in the background: proposals carry verbatim source quotes; duplicates and contradictions are detected; nothing is accepted automatically. Follow it with `ingest_job`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "content": { "type": "string", "description": "The raw text, or a JSON transcript `{\"messages\": [{\"speaker\", \"text\", \"sent_at\"}]}` when `format` is `chat-json`." },
                    "source_reference": { "type": "string", "description": "Stable locator for the material, such as a conversation id or file name; recorded as provenance." },
                    "source_kind": { "type": "string", "description": "Kind of source (default `mcp`)." },
                    "format": { "type": "string", "enum": ["text", "markdown", "chat-json"], "default": "text" },
                    "captured_at": { "type": "string", "format": "date-time", "description": "When the material was written; relative dates are resolved against it." },
                    "owner_names": { "type": "array", "items": { "type": "string" }, "description": "Names the owner goes by in the material (default: those configured)." },
                    "force": { "type": "boolean", "default": false, "description": "Extract again even if this exact material was ingested before." }
                },
                "required": ["content", "source_reference"]
            }
        },
        {
            "name": "ingest_file",
            "description": "Queue any file for extraction into the review inbox, like `ingest`: text, Markdown and chat JSON are read as they are, PDF and DOCX for their text, and audio (voice notes, recordings) is transcribed first with the `transcribe` model route; other files are refused with the reason. At most 25 MiB. Answers with what the file was read as, the transcript for audio, and the job; follow it with `ingest_job`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file_name": { "type": "string", "description": "The file's name; its extension says what it is." },
                    "content_base64": { "type": "string", "description": "The file, base64-encoded." },
                    "media_type": { "type": "string", "description": "Its media type, if known (such as `audio/ogg`)." },
                    "source_kind": { "type": "string", "description": "Kind of source (default `mcp`)." },
                    "source_reference": { "type": "string", "description": "Stable locator (default: the file name)." },
                    "captured_at": { "type": "string", "format": "date-time" },
                    "force": { "type": "boolean", "default": false }
                },
                "required": ["file_name", "content_base64"]
            }
        },
        {
            "name": "transcribe",
            "description": "What is said in an audio file, with the `transcribe` model route. Nothing is stored.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file_name": { "type": "string" },
                    "content_base64": { "type": "string", "description": "The audio, base64-encoded (at most 25 MiB)." },
                    "media_type": { "type": "string" }
                },
                "required": ["file_name", "content_base64"]
            }
        },
        {
            "name": "list_commitments",
            "description": "List open commitment entries (soonest due first); done, inbox and archived ones only on request.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_inbox": { "type": "boolean", "default": false },
                    "include_archived": { "type": "boolean", "default": false },
                    "include_completed": { "type": "boolean", "default": false, "description": "Also list commitments marked done." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500, "description": "Page size." },
                    "offset": { "type": "integer", "minimum": 0, "maximum": 10000, "description": "Where the page starts; answers carry `page.next_offset` while more follow." }
                }
            }
        },
        {
            "name": "graph",
            "description": "The knowledge graph: entries (nodes, their paths as ids) and the wikilinks between them (edges). Links resolve by path or, when unique, by file name; a link to nothing is a `missing` node. Inbox and archived entries are left out unless asked for.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "include_inbox": { "type": "boolean" },
                    "include_archived": { "type": "boolean" }
                }
            }
        },
        {
            "name": "complete_commitment",
            "description": "Mark a commitment done (it stops sending reminders), or reopen it with `reopen: true`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Commitment entry path, such as `commitments/file-taxes.md`." },
                    "completed_on": { "type": "string", "format": "date", "description": "`YYYY-MM-DD` it was done (default: today)." },
                    "reopen": { "type": "boolean", "default": false }
                },
                "required": ["path"]
            }
        },
        {
            "name": "review_inbox",
            "description": "List pending inbox items (`action: \"list\"`), or review one: `accept` (promote, with optional edits), `edit` (change it and keep it in the inbox), `merge` (fold it into the existing entry `merge_into`), or `reject` (archive it). `draft_merge` changes nothing: the chat model writes a combined body for `merge_into`, to check and pass as `body` to `merge`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "accept", "edit", "merge", "draft_merge", "reject"] },
                    "inbox_path": { "type": "string", "description": "Path under `inbox/` (required for every action except `list`)." },
                    "merge_into": { "type": "string", "description": "Existing entry path to merge into (`merge` and `draft_merge`)." },
                    "destination_path": { "type": "string", "description": "Optional destination path when accepting." },
                    "title": { "type": "string", "description": "Optional edited title when accepting." },
                    "body": { "type": "string", "description": "Optional edited Markdown body; for `merge`, the full merged body (default: appended)." },
                    "entry_type": { "type": "string", "description": "Optional edited OKF entry type when accepting." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500, "description": "Page size (`list` only)." },
                    "offset": { "type": "integer", "minimum": 0, "maximum": 10000, "description": "Where the page starts (`list` only)." },
                    "stale_after": { "type": "string", "format": "date", "description": "Optional edited `YYYY-MM-DD` staleness date." }
                },
                "required": ["action"]
            }
        },
        {
            "name": "converse",
            "description": "Talk with Mnemosyne's own assistant, which answers from the vault, proposes new knowledge to the inbox, sets reminders and reviews the inbox when asked. It keeps no memory between calls: send the conversation so far, ending with the owner's message.",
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
                        },
                        "description": "Oldest first; the last is the owner's (`user`)."
                    }
                },
                "required": ["messages"]
            }
        },
        {
            "name": "whoami",
            "description": "Check the token, and what the server offers: whether reminders are available and the entry types `remember` takes.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "reminder_settings",
            "description": "With no arguments, show the commitment reminder settings and the channels the server offers; with any of the fields, change them (fields left out keep their value; saving turns reminders on unless `enabled` is false).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "enabled": { "type": "boolean" },
                    "channels": { "type": "array", "items": { "type": "string" }, "description": "Delivery channel names; empty for none (reminders are only listed)." },
                    "lead_days": { "type": "array", "items": { "type": "integer", "minimum": 1 }, "description": "Days before the due date, such as [7, 1]." },
                    "remind_on_due_date": { "type": "boolean" },
                    "overdue_repeat_days": { "type": "integer", "minimum": 0, "description": "Repeat overdue reminders every N days; 0 reminds once." },
                    "overdue_horizon_days": { "type": "integer", "minimum": 0, "description": "Stop overdue reminders N days after the due date." },
                    "deliver_at": { "type": "string", "description": "Local time `HH:MM`." },
                    "timezone": { "type": "string", "description": "IANA time zone, such as `Asia/Yerevan`." },
                },
                "additionalProperties": false
            }
        },
        {
            "name": "list_reminders",
            "description": "Sent reminders, newest first, with how each channel delivered them.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500, "description": "Page size." },
                    "offset": { "type": "integer", "minimum": 0, "maximum": 10000, "description": "Where the page starts; answers carry `page.next_offset` while more follow." }
                }
            }
        },
        {
            "name": "set_reminder",
            "description": "Set a reminder. Exactly one of `in` (`10m`, `2h30m`, `3d`), `at` (`2026-12-16T18:30`, read in `timezone` or the owner's; or with an offset) or `cron` (five fields, such as `45 9 * * MON-FRI`, read in `timezone` or the owner's). It is delivered on `channels` or the owner's reminder channels. `link` names an entry by path.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "message": { "type": "string", "description": "What to be reminded of; one line." },
                    "in": { "type": "string", "description": "A wait: `10m`, `2h30m`, `3d`, `1w` (one minute to a year)." },
                    "at": { "type": "string", "description": "A time to come: `2026-12-16T18:30`, or RFC 3339 with an offset." },
                    "cron": { "type": "string", "description": "A repeating schedule: minute hour day-of-month month day-of-week." },
                    "timezone": { "type": "string", "description": "IANA time zone for `at` or `cron`, such as `Asia/Yerevan`." },
                    "link": { "type": "string", "description": "An entry it is about, by path (`people/sam` or `people/sam.md`)." },
                    "channels": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["message"]
            }
        },
        {
            "name": "upcoming_reminders",
            "description": "Reminders to come, soonest first: those set (with `reminder_id` to cancel) and entries' schedules.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500 },
                    "offset": { "type": "integer", "minimum": 0, "maximum": 10000 }
                }
            }
        },
        {
            "name": "cancel_reminder",
            "description": "Cancel a set reminder by its `reminder_id` (from `upcoming_reminders`).",
            "inputSchema": {
                "type": "object",
                "properties": { "reminder_id": { "type": "string" } },
                "required": ["reminder_id"]
            }
        },
        {
            "name": "snooze_reminder",
            "description": "Bring a sent reminder (by `event_id`, from `list_reminders`) back after a wait (`in`, default `10m`); it is marked done.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "event_id": { "type": "string" },
                    "in": { "type": "string" }
                },
                "required": ["event_id"]
            }
        },
        {
            "name": "reminder_done",
            "description": "Mark a sent reminder (by `event_id`) done; deliveries not yet made are dropped.",
            "inputSchema": {
                "type": "object",
                "properties": { "event_id": { "type": "string" } },
                "required": ["event_id"]
            }
        },
        {
            "name": "admin_overview",

            "description": "The configuration in force (model providers and task routes, reminder channels and schedule, ingest thresholds, git identity, owner names, entry types), stored secret names (never secrets) and the vocabularies the `administer` tool accepts.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "administer",
            "description": "Make one change; it takes effect at once, without a restart. `action` picks the change and the other fields are its arguments:\n- put_model_provider {name, adapter, base_url?, timeout_seconds? | no_timeout?: true (wait as long as the model needs), max_retries?, api_key?: {\"set\": \"...\"} | \"clear\", options?: {key: bool}}: `admin_overview` lists the adapters (catalog.adapters) and what each takes; settings an adapter does not take are refused. remove_model_provider {name}.\n- route_task {task: chat|agent|embed|transcribe, routes: [{provider, model, max_output_tokens?, reasoning_effort?: low|medium|high|max, dimensions?}, ...]}: models in the order to try them; later ones answer when earlier ones fail. `embed` takes at most one; `transcribe` (speech to text) takes models of adapters that transcribe; an empty list unroutes. Options the provider's adapter does not support are refused.\n- put_channel {name, kind: log|webhook, url?, timeout_seconds?, bearer_token?: {\"set\": \"...\"} | \"clear\"}; remove_channel {name}.\n- set_reminder_schedule {tick_seconds?, max_attempts?, max_delivery_age_hours?}.\n- set_ingest_settings {settings: {max_part_chars, max_parts, max_source_bytes, duplicate_similarity, related_similarity, max_neighbors, min_confidence}}.\n- set_committer {name, email}.\n- set_owner_names {names[]}: the names the owner goes by, so extraction knows who \"I\" is.\n- set_instructions {task: assistant|extraction, text?}: the owner's own instructions (at most 8000 characters), added after the built-in prompt (admin_overview's catalog.builtin_prompts); without `text` they are cleared.\n- put_entry_type {name, folder, description, due_dates?, extractable?}; remove_entry_type {name}: entry types, all editable and removable (not the last one). `due_dates` gives entries due dates, completion and reminders; `extractable` (default true) lets extraction propose the type.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["put_model_provider", "remove_model_provider", "route_task", "put_channel", "remove_channel", "set_reminder_schedule", "set_ingest_settings", "set_committer", "set_owner_names", "set_instructions", "put_entry_type", "remove_entry_type"]
                    }
                },
                "required": ["action"],
                "additionalProperties": true
            }
        },
        {
            "name": "provider_models",
            "description": "The models a configured provider offers, asked of the provider itself, to pick a model for `route_task`. A route may still name a model the list lacks.",
            "inputSchema": {
                "type": "object",
                "properties": { "provider": { "type": "string", "description": "A provider name from admin_overview (settings.llm.providers)." } },
                "required": ["provider"]
            }
        },
        {
            "name": "admin_history",
            "description": "Configuration revisions, newest first, with why each was made.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500, "description": "Page size." },
                    "offset": { "type": "integer", "minimum": 0, "maximum": 10000, "description": "Where the page starts; answers carry `page.next_offset` while more follow." }
                }
            }
        }
    ])
}
