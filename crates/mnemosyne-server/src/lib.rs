//! HTTP gateway for the memory service: REST API and
//! Model Context Protocol (MCP) Streamable HTTP endpoint, plus the reminder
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
pub use scheduler::run_reminder_scheduler;
pub use service::{
    FileUpload, IngestFileParams, IngestFileResponse, MAX_FILE_BYTES, MnemosyneService,
    ReminderTickReport, ServiceOptions, TranscribeParams, TranscribeResponse, TriggerTickReport,
    is_sensitive_data_present, run_ingest_worker,
};
pub use settings::{ReminderSettings, ServiceSettings, StatePaths};

pub fn build_router(service: Arc<MnemosyneService>) -> Router {
    Router::new()
        .merge(rest::rest_routes())
        .merge(mcp::mcp_routes())
        .with_state(service)
}
