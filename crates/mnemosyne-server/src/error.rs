use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use mnemosyne_capture::CaptureError;
use mnemosyne_config::ConfigError;
use mnemosyne_core::{CheckedValueError, LifecycleError};
use mnemosyne_llm::LlmError;
use mnemosyne_notify::NotifyError;
use mnemosyne_okf::OkfError;
use mnemosyne_store::StoreError;
use mnemosyne_tables::TableError;

use crate::api_types::ErrorResponse;

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    /// No token, or not the owner token.
    #[error("unauthenticated: {0}")]
    Unauthenticated(String),

    #[error("{0}")]
    Store(#[from] StoreError),

    #[error("{0}")]
    Okf(#[from] OkfError),

    #[error("{0}")]
    Lifecycle(#[from] LifecycleError),

    #[error("bad request: {0}")]
    BadRequest(String),

    #[error("not found: {0}")]
    NotFound(String),

    /// A file the server cannot read.
    #[error("unsupported: {0}")]
    Unsupported(String),

    #[error("too large: {0}")]
    TooLarge(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("configuration error: {0}")]
    Config(String),

    #[error("not configured: {0}")]
    NotConfigured(String),

    #[error("sensitive model required: {0}")]
    SensitiveModelRequired(String),

    #[error("{0}")]
    Llm(LlmError),

    #[error("{0}")]
    Notify(NotifyError),

    #[error("{0}")]
    Configuration(ConfigError),
}

impl From<CheckedValueError> for ServerError {
    fn from(error: CheckedValueError) -> Self {
        Self::BadRequest(error.to_string())
    }
}

impl From<TableError> for ServerError {
    fn from(error: TableError) -> Self {
        Self::BadRequest(error.to_string())
    }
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
            LlmError::NotConfigured(_) | LlmError::Config(_) => {
                Self::NotConfigured(error.to_string())
            }
            LlmError::SensitiveModelRequired => Self::SensitiveModelRequired(error.to_string()),
            other => Self::Llm(other),
        }
    }
}

impl From<NotifyError> for ServerError {
    fn from(error: NotifyError) -> Self {
        match error {
            NotifyError::InvalidPreference(reason) | NotifyError::InvalidTrigger(reason) => {
                Self::BadRequest(reason)
            }
            NotifyError::Config(reason) => Self::Config(reason),
            other => Self::Notify(other),
        }
    }
}

impl From<CaptureError> for ServerError {
    fn from(error: CaptureError) -> Self {
        match error {
            CaptureError::InvalidSource(reason) | CaptureError::InvalidProposal(reason) => {
                Self::BadRequest(reason)
            }
            CaptureError::NotConfigured(reason) => Self::NotConfigured(reason),
            CaptureError::Llm(llm_error) => llm_error.into(),
            CaptureError::Store(store_error) => Self::Store(store_error),
            CaptureError::Okf(okf_error) => Self::Okf(okf_error),
            CaptureError::Queue(reason) => Self::Config(format!("capture job store: {reason}")),
        }
    }
}

impl ServerError {
    pub fn status_and_code(&self) -> (StatusCode, &'static str) {
        match self {
            Self::Unauthenticated(_) => (StatusCode::UNAUTHORIZED, "unauthenticated"),
            Self::Store(StoreError::NotFound(_)) | Self::NotFound(_) => {
                (StatusCode::NOT_FOUND, "not_found")
            }
            Self::Store(
                StoreError::AlreadyExists(_) | StoreError::Conflict(_) | StoreError::Lifecycle(_),
            )
            | Self::Lifecycle(_)
            | Self::Conflict(_) => (StatusCode::CONFLICT, "conflict"),
            Self::Store(
                StoreError::InvalidInput(_)
                | StoreError::Core(_)
                | StoreError::Table(_)
                | StoreError::Notify(
                    NotifyError::InvalidPreference(_) | NotifyError::InvalidTrigger(_),
                ),
            )
            | Self::BadRequest(_)
            | Self::Okf(_) => (StatusCode::BAD_REQUEST, "bad_request"),
            Self::Store(_) | Self::Config(_) | Self::Notify(_) | Self::Configuration(_) => {
                (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
            }
            Self::NotConfigured(_) => (StatusCode::SERVICE_UNAVAILABLE, "not_configured"),
            Self::SensitiveModelRequired(_) => (StatusCode::FORBIDDEN, "sensitive_model_required"),
            Self::Llm(_) => (StatusCode::BAD_GATEWAY, "upstream_error"),
            Self::Unsupported(_) => (StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported"),
            Self::TooLarge(_) => (StatusCode::PAYLOAD_TOO_LARGE, "too_large"),
        }
    }

    pub fn json_rpc_error_code(&self) -> i32 {
        match self {
            Self::Unauthenticated(_) => -32001,
            Self::SensitiveModelRequired(_) => -32003,
            Self::Store(StoreError::NotFound(_)) | Self::NotFound(_) => -32004,
            Self::Store(
                StoreError::AlreadyExists(_) | StoreError::Conflict(_) | StoreError::Lifecycle(_),
            )
            | Self::Lifecycle(_)
            | Self::Conflict(_) => -32009,
            Self::Store(
                StoreError::InvalidInput(_)
                | StoreError::Core(_)
                | StoreError::Table(_)
                | StoreError::Notify(
                    NotifyError::InvalidPreference(_) | NotifyError::InvalidTrigger(_),
                ),
            )
            | Self::BadRequest(_)
            | Self::Okf(_)
            | Self::Unsupported(_)
            | Self::TooLarge(_) => -32602,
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
