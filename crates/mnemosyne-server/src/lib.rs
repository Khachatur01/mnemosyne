//! HTTP gateway for the memory service: REST API and
//! Model Context Protocol (MCP) Streamable HTTP endpoint, plus the trigger
//! scheduler.

pub mod admin;
pub mod api_types;
mod auth;
pub mod config;
pub mod error;
pub mod graph;
pub mod mcp;
pub mod paging;
#[cfg(test)]
mod parity;
pub mod rest;
pub mod scheduler;
pub mod service;
pub mod settings;

use std::sync::Arc;

use axum::Router;

pub use admin::{AdminAction, AdminOutcome, AdminOverview, ProviderModels, SecretUpdate};
pub use config::ServerConfig;
pub use error::ServerError;
pub use paging::{PageInfo, PageOffset, PageSize};
pub use scheduler::run_trigger_scheduler;
pub use service::{
    CaptureFileParams, CaptureFileResponse, FileUpload, MAX_FILE_BYTES, MnemosyneService,
    ServiceOptions, TranscribeParams, TranscribeResponse, TriggerTickReport,
    is_sensitive_data_present, run_capture_worker,
};
pub use settings::{ServiceSettings, StatePaths, TriggerSettings};

pub fn build_router(service: Arc<MnemosyneService>) -> Router {
    Router::new()
        .merge(rest::rest_routes())
        .merge(mcp::mcp_routes())
        .with_state(service)
}
