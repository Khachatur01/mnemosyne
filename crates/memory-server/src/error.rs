use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use memory_core::{LifecycleError, SpaceIdError};
use memory_index::IndexError;
use memory_okf::OkfError;
use memory_policy::PolicyError;
use memory_store::StoreError;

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

    #[error("not found: {0}")]
    NotFound(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("configuration error: {0}")]
    Config(String),
}

impl ServerError {
    pub fn status_and_code(&self) -> (StatusCode, &'static str) {
        match self {
            Self::Policy(PolicyError::Unauthenticated(_)) => {
                (StatusCode::UNAUTHORIZED, "unauthenticated")
            }
            Self::Policy(PolicyError::AccessDenied { .. }) => (StatusCode::FORBIDDEN, "forbidden"),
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
            Self::Store(_) | Self::Index(_) | Self::Config(_) => {
                (StatusCode::INTERNAL_SERVER_ERROR, "internal_error")
            }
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
