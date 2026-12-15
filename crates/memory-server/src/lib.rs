//! HTTP gateway for the memory service: token-authenticated REST API and
//! Model Context Protocol (MCP) Streamable HTTP endpoint, plus the reminder
//! scheduler.

pub mod api_types;
pub mod config;
pub mod error;
pub mod mcp;
pub mod rest;
pub mod scheduler;
pub mod service;

use std::sync::Arc;

use axum::Router;

pub use config::{MembershipConfig, PrincipalConfig, ServerConfig, SpaceConfig, TokenConfig};
pub use error::ServerError;
pub use scheduler::run_reminder_scheduler;
pub use service::{MemoryService, ReminderTickReport};

pub fn build_router(service: Arc<MemoryService>) -> Router {
    Router::new()
        .merge(rest::rest_routes())
        .merge(mcp::mcp_routes())
        .with_state(service)
}
