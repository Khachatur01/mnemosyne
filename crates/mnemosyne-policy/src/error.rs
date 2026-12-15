use mnemosyne_core::{SpaceId, SpaceIdError};

use crate::model::{DenialReason, Operation};

#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    #[error("turso error: {0}")]
    Turso(#[from] turso::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("json serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("invalid space id in policy database: {0}")]
    InvalidSpaceId(#[from] SpaceIdError),

    #[error("invalid token secret or hash: {0}")]
    InvalidTokenFormat(&'static str),

    #[error("unknown principal kind `{0}`")]
    UnknownPrincipalKind(String),

    #[error("unknown space role `{0}`")]
    UnknownRole(String),

    #[error("unknown policy operation `{0}`")]
    UnknownOperation(String),

    #[error("unknown audit outcome `{0}`")]
    UnknownAuditOutcome(String),

    #[error("authentication failed: {0}")]
    Unauthenticated(DenialReason),

    #[error("access denied for operation `{operation}` on space `{space}`: {reason}")]
    AccessDenied {
        reason: DenialReason,
        space: String,
        operation: Operation,
    },

    #[error("policy record not found: {0}")]
    NotFound(String),

    #[error("role `{0}` is built in and cannot be changed or removed")]
    BuiltinRole(String),

    #[error("role `{role}` is held by {holders} membership(s); reassign them first")]
    RoleInUse { role: String, holders: usize },

    #[error("role `{0}` must grant at least one space operation, and only space operations")]
    InvalidRoleOperations(String),

    #[error("cannot generate random bytes: {0}")]
    Random(String),
}

impl PolicyError {
    pub fn access_denied(
        reason: DenialReason,
        space_id: Option<&SpaceId>,
        operation: Operation,
    ) -> Self {
        Self::AccessDenied {
            reason,
            space: space_id
                .map(|id| id.as_str().to_owned())
                .unwrap_or_else(|| "*".to_owned()),
            operation,
        }
    }
}
