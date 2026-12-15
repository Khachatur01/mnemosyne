//! Token authentication (hashed, scoped, revocable), per-space role ACLs, and
//! Turso-backed audit logging behind [`PolicyStorage`].

mod error;
mod model;
mod turso_backend;

pub use error::PolicyError;
pub use model::{
    AuditEvent, AuditOutcome, AuditQuery, AuthenticatedToken, BoxPolicyFuture, DenialReason,
    NewAuditEvent, NewToken, Operation, PolicyStorage, Principal, PrincipalKind, RoleDefinition,
    SpaceMembership, SpaceRole, TokenMetadata, constant_time_hash_eq, generate_token_secret,
    hash_token_secret, normalize_token_hash,
};
pub use turso_backend::TursoPolicyStore;
