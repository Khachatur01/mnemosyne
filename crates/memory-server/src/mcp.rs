use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use chrono::{DateTime, NaiveDate, Utc};
use memory_core::{ClaimAttribution, SpaceId};
use memory_ingest::SourceFormat;
use memory_policy::Operation;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::admin::{AdminAction, AuditLogQueryParams, HistoryQueryParams};
use crate::api_types::{
    CompleteCommitmentRequest, IngestRequest, ListCommitmentsOptions, ReviewDecision,
    ReviewInboxRequest, SearchRequest, WriteInboxRequest,
};
use crate::error::ServerError;
use crate::rest::extract_bearer_token;
use crate::service::MemoryService;

const DEFAULT_MCP_PROTOCOL_VERSION: &str = "2025-03-26";
const SUPPORTED_MCP_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18"];

pub fn mcp_routes() -> Router<Arc<MemoryService>> {
    Router::new().route(
        "/mcp",
        post(handle_mcp_post)
            .get(handle_mcp_get)
            .delete(handle_mcp_delete),
    )
}

async fn handle_mcp_get(
    State(service): State<Arc<MemoryService>>,
    headers: HeaderMap,
) -> Result<StatusCode, ServerError> {
    let token = extract_bearer_token(&headers);
    service
        .policy()
        .authenticate(token, Operation::Read, None, Some("mcp:stream"))
        .await?;
    Ok(StatusCode::METHOD_NOT_ALLOWED)
}

async fn handle_mcp_delete(
    State(service): State<Arc<MemoryService>>,
    headers: HeaderMap,
) -> Result<StatusCode, ServerError> {
    let token = extract_bearer_token(&headers);
    service
        .policy()
        .authenticate(token, Operation::Read, None, Some("mcp:session-close"))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn handle_mcp_post(
    State(service): State<Arc<MemoryService>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ServerError> {
    let token = extract_bearer_token(&headers);
    // Authenticate at the HTTP gateway boundary so missing, malformed, or
    // revoked tokens always receive HTTP 401 and an audit entry.
    service
        .policy()
        .authenticate(token, Operation::Read, None, Some("mcp:http"))
        .await?;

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
    service: &MemoryService,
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
                        "name": "memory-server",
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
struct McpSearchArgs {
    query: String,
    #[serde(default)]
    space: Option<SpaceId>,
    #[serde(default)]
    spaces: Vec<SpaceId>,
    #[serde(default)]
    entry_types: Vec<String>,
    #[serde(default)]
    include_inbox: bool,
    #[serde(default)]
    include_archived: bool,
    #[serde(default)]
    as_of_date: Option<NaiveDate>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct McpReadArgs {
    space: String,
    path: String,
}

#[derive(Debug, Deserialize)]
struct McpRememberArgs {
    space: String,
    entry_type: String,
    title: String,
    body: String,
    #[serde(default)]
    attribution: Option<ClaimAttribution>,
    #[serde(default)]
    sources: Vec<String>,
    #[serde(default)]
    target_path: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    stale_after: Option<NaiveDate>,
    #[serde(default)]
    due: Option<NaiveDate>,
    #[serde(default)]
    extra: BTreeMap<String, Value>,
}

#[derive(Debug, Deserialize)]
struct McpIngestArgs {
    space: String,
    content: String,
    #[serde(default = "default_ingest_source_kind")]
    source_kind: String,
    source_reference: String,
    #[serde(default)]
    format: SourceFormat,
    #[serde(default)]
    captured_at: Option<DateTime<Utc>>,
    #[serde(default)]
    owner_names: Vec<String>,
    #[serde(default)]
    force: bool,
}

fn default_ingest_source_kind() -> String {
    "mcp".to_owned()
}

#[derive(Debug, Deserialize)]
struct McpListCommitmentsArgs {
    #[serde(default)]
    space: Option<SpaceId>,
    #[serde(default)]
    spaces: Vec<SpaceId>,
    #[serde(default)]
    include_inbox: bool,
    #[serde(default)]
    include_archived: bool,
    #[serde(default)]
    include_completed: bool,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct McpCompleteCommitmentArgs {
    space: String,
    path: String,
    #[serde(default)]
    completed_on: Option<NaiveDate>,
    #[serde(default)]
    reopen: bool,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum McpReviewAction {
    List,
    Accept,
    Reject,
    Edit,
    Merge,
}

#[derive(Debug, Deserialize)]
struct McpReviewInboxArgs {
    space: String,
    #[serde(default = "default_review_action")]
    action: McpReviewAction,
    #[serde(default)]
    inbox_path: Option<String>,
    #[serde(default)]
    destination_path: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    entry_type: Option<String>,
    #[serde(default)]
    stale_after: Option<NaiveDate>,
    #[serde(default)]
    merge_into: Option<String>,
}

fn default_review_action() -> McpReviewAction {
    McpReviewAction::List
}

async fn handle_tool_call(
    service: &MemoryService,
    raw_token: Option<&str>,
    params: Value,
) -> Result<Value, McpCallFailure> {
    let parsed: ToolCallParams = serde_json::from_value(params).map_err(|error| {
        McpCallFailure::InvalidParams(format!("invalid tools/call params: {error}"))
    })?;

    match parsed.name.as_str() {
        "search" => {
            let mut args: McpSearchArgs =
                serde_json::from_value(parsed.arguments).map_err(|error| {
                    McpCallFailure::InvalidParams(format!("invalid `search` arguments: {error}"))
                })?;
            if let Some(single_space) = args.space.take()
                && !args.spaces.contains(&single_space)
            {
                args.spaces.insert(0, single_space);
            }
            let response = service
                .search(
                    raw_token,
                    SearchRequest {
                        query: args.query,
                        spaces: args.spaces,
                        entry_types: args.entry_types,
                        include_inbox: args.include_inbox,
                        include_archived: args.include_archived,
                        as_of_date: args.as_of_date,
                        limit: args.limit,
                    },
                )
                .await?;
            Ok(serde_json::to_value(response).expect("serializable SearchResponse"))
        }
        "read" => {
            let args: McpReadArgs = serde_json::from_value(parsed.arguments).map_err(|error| {
                McpCallFailure::InvalidParams(format!("invalid `read` arguments: {error}"))
            })?;
            let response = service
                .read_entry(raw_token, &args.space, &args.path)
                .await?;
            Ok(serde_json::to_value(response).expect("serializable EntryView"))
        }
        "remember" => {
            let args: McpRememberArgs =
                serde_json::from_value(parsed.arguments).map_err(|error| {
                    McpCallFailure::InvalidParams(format!("invalid `remember` arguments: {error}"))
                })?;
            let response = service
                .write_inbox(
                    raw_token,
                    &args.space,
                    WriteInboxRequest {
                        entry_type: args.entry_type,
                        title: args.title,
                        body: args.body,
                        attribution: args.attribution,
                        sources: args.sources,
                        target_path: args.target_path.or(args.path),
                        stale_after: args.stale_after,
                        due: args.due,
                        extra: args.extra,
                    },
                )
                .await?;
            Ok(serde_json::to_value(response).expect("serializable WriteInboxResponse"))
        }
        "ingest" => {
            let args: McpIngestArgs =
                serde_json::from_value(parsed.arguments).map_err(|error| {
                    McpCallFailure::InvalidParams(format!("invalid `ingest` arguments: {error}"))
                })?;
            let response = service
                .ingest(
                    raw_token,
                    &args.space,
                    IngestRequest {
                        source_kind: args.source_kind,
                        source_reference: args.source_reference,
                        format: args.format,
                        content: args.content,
                        captured_at: args.captured_at,
                        owner_names: args.owner_names,
                        force: args.force,
                    },
                )
                .await?;
            Ok(serde_json::to_value(response).expect("serializable IngestResponse"))
        }
        "list_commitments" => {
            let mut args: McpListCommitmentsArgs = serde_json::from_value(parsed.arguments)
                .map_err(|error| {
                    McpCallFailure::InvalidParams(format!(
                        "invalid `list_commitments` arguments: {error}"
                    ))
                })?;
            if let Some(single_space) = args.space.take()
                && !args.spaces.contains(&single_space)
            {
                args.spaces.insert(0, single_space);
            }
            let explicit = (!args.spaces.is_empty()).then_some(args.spaces.as_slice());
            let response = service
                .list_commitments(
                    raw_token,
                    explicit,
                    ListCommitmentsOptions {
                        include_inbox: args.include_inbox,
                        include_archived: args.include_archived,
                        include_completed: args.include_completed,
                        limit: args.limit,
                    },
                )
                .await?;
            Ok(serde_json::to_value(response).expect("serializable ListCommitmentsResponse"))
        }
        "complete_commitment" => {
            let args: McpCompleteCommitmentArgs = serde_json::from_value(parsed.arguments)
                .map_err(|error| {
                    McpCallFailure::InvalidParams(format!(
                        "invalid `complete_commitment` arguments: {error}"
                    ))
                })?;
            let response = service
                .complete_commitment(
                    raw_token,
                    &args.space,
                    CompleteCommitmentRequest {
                        path: args.path,
                        completed_on: args.completed_on,
                        reopen: args.reopen,
                    },
                )
                .await?;
            Ok(serde_json::to_value(response).expect("serializable CompleteCommitmentResponse"))
        }
        "review_inbox" => {
            let args: McpReviewInboxArgs =
                serde_json::from_value(parsed.arguments).map_err(|error| {
                    McpCallFailure::InvalidParams(format!(
                        "invalid `review_inbox` arguments: {error}"
                    ))
                })?;
            match args.action {
                McpReviewAction::List => {
                    let response = service.list_inbox(raw_token, &args.space).await?;
                    Ok(serde_json::to_value(response).expect("serializable ListInboxResponse"))
                }
                McpReviewAction::Accept
                | McpReviewAction::Reject
                | McpReviewAction::Edit
                | McpReviewAction::Merge => {
                    let inbox_path = args.inbox_path.ok_or_else(|| {
                        McpCallFailure::InvalidParams(
                            "`inbox_path` is required for every action except `list`".to_owned(),
                        )
                    })?;
                    let decision = match args.action {
                        McpReviewAction::Accept => ReviewDecision::Accept,
                        McpReviewAction::Reject => ReviewDecision::Reject,
                        McpReviewAction::Edit => ReviewDecision::Edit,
                        McpReviewAction::Merge => ReviewDecision::Merge,
                        McpReviewAction::List => unreachable!("handled above"),
                    };
                    let response = service
                        .review_inbox(
                            raw_token,
                            &args.space,
                            ReviewInboxRequest {
                                inbox_path,
                                decision,
                                destination_path: args.destination_path,
                                title: args.title,
                                body: args.body,
                                entry_type: args.entry_type,
                                stale_after: args.stale_after,
                                merge_into: args.merge_into,
                            },
                        )
                        .await?;
                    Ok(serde_json::to_value(response).expect("serializable ReviewInboxResponse"))
                }
            }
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
        "admin_history" => {
            let args: HistoryQueryParams =
                serde_json::from_value(parsed.arguments).map_err(|error| {
                    McpCallFailure::InvalidParams(format!(
                        "invalid `admin_history` arguments: {error}"
                    ))
                })?;
            let revisions = service.admin_history(raw_token, args.limit).await?;
            Ok(json!({ "revisions": revisions }))
        }
        "audit_log" => {
            let args: AuditLogQueryParams =
                serde_json::from_value(parsed.arguments).map_err(|error| {
                    McpCallFailure::InvalidParams(format!("invalid `audit_log` arguments: {error}"))
                })?;
            let events = service.admin_audit_log(raw_token, args).await?;
            Ok(json!({ "events": events }))
        }
        unknown => Err(McpCallFailure::UnknownTool(unknown.to_owned())),
    }
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "search",
            "description": "Search reviewed knowledge entries across authorized spaces with BM25, semantic, lifecycle, and staleness ranking.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search text (empty string lists by type/space filter)." },
                    "space": { "type": "string", "description": "Optional single space slug." },
                    "spaces": { "type": "array", "items": { "type": "string" }, "description": "Optional list of space slugs to search." },
                    "entry_types": { "type": "array", "items": { "type": "string" }, "description": "Filter by OKF entry `type` values." },
                    "include_inbox": { "type": "boolean", "default": false },
                    "include_archived": { "type": "boolean", "default": false },
                    "include_completed": { "type": "boolean", "default": false, "description": "Also list commitments marked done." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200 }
                },
                "required": ["query"]
            }
        },
        {
            "name": "read",
            "description": "Read an OKF entry (or `index.md`) and its outgoing wikilinks and incoming backlinks from a space.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "space": { "type": "string", "description": "Space slug." },
                    "path": { "type": "string", "description": "Relative Markdown entry path inside the space (e.g. `people/sam.md` or `index.md`)." }
                },
                "required": ["space", "path"]
            }
        },
        {
            "name": "remember",
            "description": "Propose a new memory entry into a space's review inbox with provenance and claim attribution. Exact and near-duplicates of existing entries are reported instead of saved (`outcome: duplicate`); contradictions with existing entries are marked for the reviewer.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "space": { "type": "string", "description": "Target space slug." },
                    "entry_type": { "type": "string", "description": "OKF entry type (e.g. `commitment`, `decision`, `person`, `preference`, `concept`)." },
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
                    "due": { "type": "string", "format": "date", "description": "Optional `YYYY-MM-DD` due date for commitments." }
                },
                "required": ["space", "entry_type", "title", "body"]
            }
        },
        {
            "name": "ingest",
            "description": "Archive raw material (notes, a document, a chat transcript) and extract proposed entries from it into the space's review inbox. Each proposal carries verbatim source quotes; duplicates and contradictions are detected. Nothing is accepted automatically.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "space": { "type": "string", "description": "Target space slug." },
                    "content": { "type": "string", "description": "The raw text, or a JSON transcript `{\"messages\": [{\"speaker\", \"text\", \"sent_at\"}]}` when `format` is `chat-json`." },
                    "source_reference": { "type": "string", "description": "Stable locator for the material, such as a conversation id or file name; recorded as provenance." },
                    "source_kind": { "type": "string", "description": "Kind of source (default `mcp`)." },
                    "format": { "type": "string", "enum": ["text", "markdown", "chat-json"], "default": "text" },
                    "captured_at": { "type": "string", "format": "date-time", "description": "When the material was written; relative dates are resolved against it." },
                    "owner_names": { "type": "array", "items": { "type": "string" }, "description": "Names the space owner goes by in the material." },
                    "force": { "type": "boolean", "default": false, "description": "Extract again even if this exact material was ingested before." }
                },
                "required": ["space", "content", "source_reference"]
            }
        },
        {
            "name": "list_commitments",
            "description": "List open commitment entries (soonest due first) across authorized spaces; done, inbox and archived ones only on request.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "space": { "type": "string", "description": "Optional single space slug." },
                    "spaces": { "type": "array", "items": { "type": "string" }, "description": "Optional list of space slugs." },
                    "include_inbox": { "type": "boolean", "default": false },
                    "include_archived": { "type": "boolean", "default": false },
                    "limit": { "type": "integer", "minimum": 1 }
                }
            }
        },
        {
            "name": "complete_commitment",
            "description": "Mark a commitment done (it stops sending reminders), or reopen it with `reopen: true`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "space": { "type": "string", "description": "Space slug." },
                    "path": { "type": "string", "description": "Commitment entry path, such as `commitments/file-taxes.md`." },
                    "completed_on": { "type": "string", "format": "date", "description": "`YYYY-MM-DD` it was done (default: today)." },
                    "reopen": { "type": "boolean", "default": false }
                },
                "required": ["space", "path"]
            }
        },
        {
            "name": "review_inbox",
            "description": "List pending inbox items in a space (`action: \"list\"`), or review one: `accept` (promote, with optional edits), `edit` (change it and keep it in the inbox), `merge` (fold it into the existing entry `merge_into`), or `reject` (archive it).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "space": { "type": "string", "description": "Space slug." },
                    "action": { "type": "string", "enum": ["list", "accept", "edit", "merge", "reject"] },
                    "inbox_path": { "type": "string", "description": "Path under `inbox/` (required for every action except `list`)." },
                    "merge_into": { "type": "string", "description": "Existing entry path to merge into (`merge` only)." },
                    "destination_path": { "type": "string", "description": "Optional destination path when accepting." },
                    "title": { "type": "string", "description": "Optional edited title when accepting." },
                    "body": { "type": "string", "description": "Optional edited Markdown body; for `merge`, the full merged body (default: appended)." },
                    "entry_type": { "type": "string", "description": "Optional edited OKF entry type when accepting." },
                    "stale_after": { "type": "string", "format": "date", "description": "Optional edited `YYYY-MM-DD` staleness date." }
                },
                "required": ["space", "action"]
            }
        },
        {
            "name": "admin_overview",
            "description": "Admins only: the configuration in force (spaces, model providers and task routes, reminder channels and schedule, ingest thresholds, git identity), principals, memberships, tokens (never secrets), stored secret names and the vocabularies the `administer` tool accepts.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "administer",
            "description": "Admins only: make one change; it takes effect at once, without a restart. `action` picks the change and the other fields are its arguments:\n- put_space {space_id, path?, sensitive?, owner_names?, owner?}: add a space (git repository, created if missing; owner defaults to you) or change one.\n- remove_space {space_id}: detach it (the repository stays on disk).\n- put_principal {principal_id, display_name, kind: user|agent, admin?}; remove_principal {principal_id}.\n- set_membership {space_id, principal_id, role: owner|editor|reader|agent-only}; remove_membership {space_id, principal_id}.\n- issue_token {principal_id, operations[], spaces[] | all_spaces: true, token_id?, description?}: the secret is returned once.\n- revoke_token {token_id}.\n- put_model_provider {name, kind: anthropic|openai-compatible|hashing, base_url?, timeout_seconds?, max_retries?, server_fallbacks?, api_key?: {\"set\": \"...\"} | \"clear\"}; remove_model_provider {name}.\n- route_task {task: extract|embed|summarize|sensitive|conflict_check, route: {provider, model, max_tokens?, effort?, dimensions?} | null}.\n- put_channel {name, kind: log|webhook, url?, timeout_seconds?, bearer_token?: {\"set\": \"...\"} | \"clear\"}; remove_channel {name}.\n- set_reminder_schedule {tick_seconds?, max_attempts?, max_delivery_age_hours?}.\n- set_ingest_settings {settings: {max_part_chars, max_parts, max_source_bytes, duplicate_similarity, related_similarity, max_neighbors, min_confidence}}.\n- set_committer {name, email}.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["put_space", "remove_space", "put_principal", "remove_principal", "set_membership", "remove_membership", "issue_token", "revoke_token", "put_model_provider", "remove_model_provider", "route_task", "put_channel", "remove_channel", "set_reminder_schedule", "set_ingest_settings", "set_committer"]
                    }
                },
                "required": ["action"],
                "additionalProperties": true
            }
        },
        {
            "name": "admin_history",
            "description": "Admins only: configuration revisions, newest first, with who made each and why.",
            "inputSchema": {
                "type": "object",
                "properties": { "limit": { "type": "integer", "minimum": 1 } }
            }
        },
        {
            "name": "audit_log",
            "description": "Admins only: the security audit log (allowed and denied requests), newest first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1 },
                    "space": { "type": "string" },
                    "outcome": { "type": "string", "enum": ["allowed", "denied"] }
                }
            }
        }
    ])
}
