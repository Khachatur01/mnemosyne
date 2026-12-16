use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use mnemosyne_config::ConfigError;
use mnemosyne_core::{LifecycleError, SpaceIdError};
use mnemosyne_index::IndexError;
use mnemosyne_ingest::IngestError;
use mnemosyne_llm::LlmError;
use mnemosyne_notify::NotifyError;
use mnemosyne_okf::OkfError;
use mnemosyne_policy::PolicyError;
use mnemosyne_store::StoreError;

use crate::api_types::ErrorResponse;

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("{0}")]
    Policy(#[from] PolicyError),

    #[error("{0}")]
    Store(#[from] StoreError),

    #[error("{0}")]
    Index(#[from] IndexError),

    #[error("{0}")]
    Okf(#[from] OkfError),

    #[error("{0}")]
    InvalidSpaceId(#[from] SpaceIdError),

    #[error("{0}")]
    Lifecycle(#[from] LifecycleError),

    #[error("bad request: {0}")]
    BadRequest(String),

    /// Refused for a reason the policy store does not model, such as an
    /// agent that works for nobody.
    #[error("forbidden: {0}")]
    Forbidden(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("conflict: {0}")]
    Conflict(String),

    /// Someone stopped the work before it finished.
    #[error("cancelled")]
    Cancelled,

    #[error("configuration error: {0}")]
    Config(String),

    #[error("not configured: {0}")]
    NotConfigured(String),

    #[error("too many attempts: {0}")]
    TooManyAttempts(String),

    #[error("{0}")]
    Llm(LlmError),

    #[error("{0}")]
    Notify(NotifyError),

    #[error("{0}")]
    Configuration(ConfigError),
}

impl From<ConfigError> for ServerError {
    fn from(error: ConfigError) -> Self {
        match error {
            ConfigError::Conflict { .. } => Self::Conflict(error.to_string()),
            other => Self::Configuration(other),
        }
    }
}

impl From<LlmError> for ServerError {
    fn from(error: LlmError) -> Self {
        match error {
            LlmError::Unrouted(_) | LlmError::Config(_) => Self::NotConfigured(error.to_string()),
            other => Self::Llm(other),
        }
    }
}

impl From<NotifyError> for ServerError {
    fn from(error: NotifyError) -> Self {
        match error {
            NotifyError::InvalidPreference(reason) => Self::BadRequest(reason),
            NotifyError::Config(reason) => Self::Config(reason),
            other => Self::Notify(other),
        }
    }
}

impl From<IngestError> for ServerError {
    fn from(error: IngestError) -> Self {
        match error {
            IngestError::InvalidSource(reason) | IngestError::InvalidProposal(reason) => {
                Self::BadRequest(reason)
            }
            IngestError::NotConfigured(reason) => Self::NotConfigured(reason),
            IngestError::Llm(llm_error) => llm_error.into(),
            IngestError::Store(store_error) => Self::Store(store_error),
            IngestError::Index(index_error) => Self::Index(index_error),
            IngestError::Okf(okf_error) => Self::Okf(okf_error),
            IngestError::Queue(reason) => Self::Config(format!("ingest queue: {reason}")),
            IngestError::Cancelled => Self::Cancelled,
        }
    }
}

impl ServerError {
    pub fn status_and_code(&self) -> (StatusCode, &'static str) {
        match self {
            Self::Policy(PolicyError::Unauthenticated(_)) => {
                (StatusCode::UNAUTHORIZED, "unauthenticated")
            }
            Self::Policy(PolicyError::AccessDenied { .. }) => (StatusCode::FORBIDDEN, "forbidden"),
            Self::Forbidden(_) => (StatusCode::FORBIDDEN, "forbidden"),
            Self::Cancelled => (StatusCode::CONFLICT, "cancelled"),
            Self::Policy(PolicyError::RoleInUse { .. } | PolicyError::BuiltinRole(_)) => {
                (StatusCode::CONFLICT, "conflict")
            }
            Self::Policy(PolicyError::InvalidRoleOperations(_) | PolicyError::UnknownRole(_)) => {
                (StatusCode::BAD_REQUEST, "bad_request")
            }
            Self::Policy(_) => (StatusCode::INTERNAL_SERVER_ERROR, "policy_error"),
            Self::Store(StoreError::NotFound(_)) | Self::NotFound(_) => {
                (StatusCode::NOT_FOUND, "not_found")
            }
            Self::Store(StoreError::AlreadyExists(_)) | Self::Lifecycle(_) | Self::Conflict(_) => {
                (StatusCode::CONFLICT, "conflict")
            }
            Self::Store(StoreError::InvalidPath(..))
            | Self::InvalidSpaceId(_)
            | Self::BadRequest(_)
            | Self::Okf(_) => (StatusCode::BAD_REQUEST, "bad_request"),
            Self::Store(_)
            | Self::Index(_)
            | Self::Config(_)
            | Self::Notify(_)
            | Self::Configuration(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal_error"),
            Self::NotConfigured(_) => (StatusCode::SERVICE_UNAVAILABLE, "not_configured"),
            Self::TooManyAttempts(_) => (StatusCode::TOO_MANY_REQUESTS, "too_many_attempts"),
            Self::Llm(_) => (StatusCode::BAD_GATEWAY, "upstream_error"),
        }
    }

    pub fn json_rpc_error_code(&self) -> i32 {
        match self {
            Self::Policy(PolicyError::Unauthenticated(_)) => -32001,
            Self::Policy(PolicyError::AccessDenied { .. }) => -32003,
            Self::Store(StoreError::NotFound(_)) | Self::NotFound(_) => -32004,
            Self::Store(StoreError::AlreadyExists(_)) | Self::Lifecycle(_) | Self::Conflict(_) => {
                -32009
            }
            Self::Store(StoreError::InvalidPath(..))
            | Self::InvalidSpaceId(_)
            | Self::BadRequest(_)
            | Self::Okf(_) => -32602,
            _ => -32603,
        }
    }
}

impl IntoResponse for ServerError {
    fn into_response(self) -> Response {
        let (status, code) = self.status_and_code();
        let payload = ErrorResponse {
            code: code.to_owned(),
            error: self.to_string(),
        };
        (status, Json(payload)).into_response()
    }
}
