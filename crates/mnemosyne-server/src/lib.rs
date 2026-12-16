//! HTTP gateway for the memory service: token-authenticated REST API and
//! Model Context Protocol (MCP) Streamable HTTP endpoint, plus the reminder
//! scheduler.

pub mod admin;
pub mod api_types;
pub mod config;
pub mod error;
pub mod graph;
pub mod mcp;
pub mod paging;
#[cfg(test)]
mod parity;
pub mod rest;
mod restructure;
pub mod scheduler;
pub mod service;
pub mod settings;

use std::sync::Arc;

use axum::Router;

pub use admin::{
    AdminAction, AdminOutcome, AdminOverview, IssuedToken, ProviderModels, SecretUpdate,
};
pub use config::{MembershipConfig, PrincipalConfig, ServerConfig, SpaceConfig, TokenConfig};
pub use error::ServerError;
pub use paging::{PageInfo, PageOffset, PageSize};
pub use scheduler::run_reminder_scheduler;
pub use service::{
    MnemosyneService, ReminderTickReport, ServiceOptions, run_conflict_checker, run_ingest_worker,
};
pub use settings::{ReminderSettings, ServiceSettings, StatePaths};

pub fn build_router(service: Arc<MnemosyneService>) -> Router {
    Router::new()
        .merge(rest::rest_routes())
        .merge(mcp::mcp_routes())
        .with_state(service)
}
