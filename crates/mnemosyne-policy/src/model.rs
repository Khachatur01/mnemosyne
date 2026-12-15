use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use mnemosyne_core::SpaceId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::error::PolicyError;

pub type BoxPolicyFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, PolicyError>> + Send + 'a>>;

const SHA256_HEX_LENGTH: usize = 64;
const MIN_RAW_TOKEN_LENGTH: usize = 12;

/// Whether a principal represents a human user or an automated agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PrincipalKind {
    User,
    Agent,
}

impl PrincipalKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Agent => "agent",
        }
    }
}

impl fmt::Display for PrincipalKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for PrincipalKind {
    type Err = PolicyError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "user" => Ok(Self::User),
            "agent" => Ok(Self::Agent),
            other => Err(PolicyError::UnknownPrincipalKind(other.to_owned())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Principal {
    pub principal_id: String,
    pub display_name: String,
    pub kind: PrincipalKind,
    /// May change server configuration and access (users only).
    #[serde(default)]
    pub admin: bool,
}

impl Principal {
    pub fn new(
        principal_id: impl Into<String>,
        display_name: impl Into<String>,
        kind: PrincipalKind,
    ) -> Self {
        Self {
            principal_id: principal_id.into(),
            display_name: display_name.into(),
            kind,
            admin: false,
        }
    }

    pub fn with_admin(mut self, admin: bool) -> Self {
        self.admin = admin;
        self
    }
}

/// Fine-grained operations gated by both token scopes and space roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Search,
    Read,
    ListCommitments,
    WriteInbox,
    ReviewInbox,
    /// Mark a commitment done or reopen it (changes a live entry).
    UpdateCommitment,
    ManageSpace,
    /// Read and change one's own reminder settings and reminders. Not tied
    /// to a space: checked against the token scope only.
    ManageNotifications,
    /// Change server configuration and access: spaces, models, reminder
    /// channels, principals, memberships and tokens. Only for user
    /// principals marked admin; not tied to a space.
    Administer,
}

impl Operation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Read => "read",
            Self::ListCommitments => "list_commitments",
            Self::WriteInbox => "write_inbox",
            Self::ReviewInbox => "review_inbox",
            Self::UpdateCommitment => "update_commitment",
            Self::ManageSpace => "manage_space",
            Self::ManageNotifications => "manage_notifications",
            Self::Administer => "administer",
        }
    }

    pub fn all() -> BTreeSet<Self> {
        BTreeSet::from([
            Self::Search,
            Self::Read,
            Self::ListCommitments,
            Self::WriteInbox,
            Self::ReviewInbox,
            Self::UpdateCommitment,
            Self::ManageSpace,
            Self::ManageNotifications,
            Self::Administer,
        ])
    }

    pub fn editor_default() -> BTreeSet<Self> {
        BTreeSet::from([
            Self::Search,
            Self::Read,
            Self::ListCommitments,
            Self::WriteInbox,
            Self::ReviewInbox,
            Self::UpdateCommitment,
            Self::ManageNotifications,
        ])
    }

    pub fn agent_default() -> BTreeSet<Self> {
        BTreeSet::from([
            Self::Search,
            Self::Read,
            Self::ListCommitments,
            Self::WriteInbox,
        ])
    }

    pub fn read_only() -> BTreeSet<Self> {
        BTreeSet::from([
            Self::Search,
            Self::Read,
            Self::ListCommitments,
            Self::ManageNotifications,
        ])
    }

    /// Whether the operation acts inside a space and so needs a membership
    /// role; personal and server operations are checked by token scope and
    /// principal instead.
    pub fn is_space_scoped(self) -> bool {
        !matches!(self, Self::ManageNotifications | Self::Administer)
    }
}

impl fmt::Display for Operation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for Operation {
    type Err = PolicyError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "search" => Ok(Self::Search),
            "read" => Ok(Self::Read),
            "list_commitments" => Ok(Self::ListCommitments),
            "write_inbox" => Ok(Self::WriteInbox),
            "review_inbox" => Ok(Self::ReviewInbox),
            "update_commitment" => Ok(Self::UpdateCommitment),
            "manage_notifications" => Ok(Self::ManageNotifications),
            "manage_space" => Ok(Self::ManageSpace),
            "administer" => Ok(Self::Administer),
            other => Err(PolicyError::UnknownOperation(other.to_owned())),
        }
    }
}

/// The name of a role a principal holds in a space. Roles are defined by
/// admins (see [`RoleDefinition`]); `owner` is built in and always grants
/// every space operation.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SpaceRole(String);

impl SpaceRole {
    pub const OWNER: &'static str = "owner";

    pub fn new(name: &str) -> Result<Self, PolicyError> {
        let valid = !name.is_empty()
            && name.len() <= 64
            && name
                .chars()
                .next()
                .is_some_and(|first| first.is_ascii_lowercase())
            && name.chars().all(|character| {
                character.is_ascii_lowercase()
                    || character.is_ascii_digit()
                    || matches!(character, '-' | '_')
            });
        if valid {
            Ok(Self(name.to_owned()))
        } else {
            Err(PolicyError::UnknownRole(name.to_owned()))
        }
    }

    /// The built-in role with every space operation.
    pub fn owner() -> Self {
        Self(Self::OWNER.to_owned())
    }

    /// Seeded default: read, write, review and complete.
    pub fn editor() -> Self {
        Self("editor".to_owned())
    }

    /// Seeded default: read only.
    pub fn reader() -> Self {
        Self("reader".to_owned())
    }

    /// Seeded default: read and propose, never review.
    pub fn agent_only() -> Self {
        Self("agent-only".to_owned())
    }

    pub fn is_owner(&self) -> bool {
        self.0 == Self::OWNER
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SpaceRole {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for SpaceRole {
    type Err = PolicyError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::new(text)
    }
}

impl TryFrom<String> for SpaceRole {
    type Error = PolicyError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<SpaceRole> for String {
    fn from(role: SpaceRole) -> Self {
        role.0
    }
}

/// A role and the space operations it grants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleDefinition {
    pub name: SpaceRole,
    pub description: String,
    /// Space operations only; never empty.
    pub operations: BTreeSet<Operation>,
    /// `owner`: cannot be changed or removed.
    pub builtin: bool,
}

impl RoleDefinition {
    pub fn allows(&self, operation: Operation) -> bool {
        operation.is_space_scoped() && self.operations.contains(&operation)
    }

    /// The operations `owner` grants: every space operation.
    pub fn owner_operations() -> BTreeSet<Operation> {
        Operation::all()
            .into_iter()
            .filter(|operation| operation.is_space_scoped())
            .collect()
    }
}

/// A new random bearer secret: `mem_` and 64 hex digits (256 bits).
pub fn generate_token_secret() -> Result<String, PolicyError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|error| PolicyError::Random(error.to_string()))?;
    Ok(format!("mem_{}", encode_hex_lower(&bytes)))
}

/// Computes the lowercase SHA-256 hex digest of a raw bearer token secret.
pub fn hash_token_secret(raw_secret: &str) -> Result<String, PolicyError> {
    let trimmed = raw_secret.trim();
    if trimmed.len() < MIN_RAW_TOKEN_LENGTH {
        return Err(PolicyError::InvalidTokenFormat(
            "raw token must be at least 12 characters",
        ));
    }
    let digest = Sha256::digest(trimmed.as_bytes());
    Ok(encode_hex_lower(&digest))
}

/// Validates and normalizes a precomputed 64-character SHA-256 hex token digest.
pub fn normalize_token_hash(hash_hex: &str) -> Result<String, PolicyError> {
    let trimmed = hash_hex.trim().to_ascii_lowercase();
    if trimmed.len() != SHA256_HEX_LENGTH
        || !trimmed
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    {
        return Err(PolicyError::InvalidTokenFormat(
            "token hash must be a 64-character hexadecimal SHA-256 digest",
        ));
    }
    Ok(trimmed)
}

/// Constant-time comparison between two hex digests so verification never leaks
/// prefix length through timing differences.
pub fn constant_time_hash_eq(left_hex: &str, right_hex: &str) -> bool {
    left_hex.as_bytes().ct_eq(right_hex.as_bytes()).into()
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        output.push(HEX_DIGITS[(byte >> 4) as usize] as char);
        output.push(HEX_DIGITS[(byte & 0x0f) as usize] as char);
    }
    output
}

/// Input specification for registering a hashed, scoped API token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewToken {
    pub token_id: String,
    pub token_hash: String,
    pub principal_id: String,
    pub description: Option<String>,
    pub allowed_spaces: BTreeSet<SpaceId>,
    /// Covers every space the principal is a member of, including later ones.
    pub all_spaces: bool,
    pub allowed_operations: BTreeSet<Operation>,
}

impl NewToken {
    pub fn from_raw_secret(
        token_id: impl Into<String>,
        raw_secret: &str,
        principal_id: impl Into<String>,
        allowed_spaces: BTreeSet<SpaceId>,
        allowed_operations: BTreeSet<Operation>,
    ) -> Result<Self, PolicyError> {
        let token_id = token_id.into();
        if token_id.trim().is_empty() {
            return Err(PolicyError::InvalidTokenFormat("token_id cannot be empty"));
        }
        let token_hash = hash_token_secret(raw_secret)?;
        Ok(Self {
            token_id,
            token_hash,
            principal_id: principal_id.into(),
            description: None,
            allowed_spaces,
            all_spaces: false,
            allowed_operations,
        })
    }

    pub fn from_token_hash(
        token_id: impl Into<String>,
        token_hash: &str,
        principal_id: impl Into<String>,
        allowed_spaces: BTreeSet<SpaceId>,
        allowed_operations: BTreeSet<Operation>,
    ) -> Result<Self, PolicyError> {
        let token_id = token_id.into();
        if token_id.trim().is_empty() {
            return Err(PolicyError::InvalidTokenFormat("token_id cannot be empty"));
        }
        let normalized_hash = normalize_token_hash(token_hash)?;
        Ok(Self {
            token_id,
            token_hash: normalized_hash,
            principal_id: principal_id.into(),
            description: None,
            allowed_spaces,
            all_spaces: false,
            allowed_operations,
        })
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn with_all_spaces(mut self, all_spaces: bool) -> Self {
        self.all_spaces = all_spaces;
        self
    }
}

/// Stored metadata for a token (never includes any plaintext secret).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenMetadata {
    pub token_id: String,
    pub principal_id: String,
    pub description: Option<String>,
    pub allowed_spaces: BTreeSet<SpaceId>,
    #[serde(default)]
    pub all_spaces: bool,
    pub allowed_operations: BTreeSet<Operation>,
    pub created_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
}

impl TokenMetadata {
    pub fn is_revoked(&self) -> bool {
        self.revoked_at.is_some()
    }
}

/// Verified caller identity and token scopes produced by authentication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedToken {
    pub token_id: String,
    pub principal: Principal,
    pub allowed_spaces: BTreeSet<SpaceId>,
    pub all_spaces: bool,
    pub allowed_operations: BTreeSet<Operation>,
}

impl AuthenticatedToken {
    /// Whether the token scope includes `space_id` (membership is checked separately).
    pub fn covers_space(&self, space_id: &SpaceId) -> bool {
        self.all_spaces || self.allowed_spaces.contains(space_id)
    }
}

/// A principal's role in one space.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceMembership {
    pub space_id: SpaceId,
    pub principal_id: String,
    pub role: SpaceRole,
    pub granted_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditOutcome {
    Allowed,
    Denied,
}

impl AuditOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::Denied => "denied",
        }
    }
}

impl fmt::Display for AuditOutcome {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for AuditOutcome {
    type Err = PolicyError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "allowed" => Ok(Self::Allowed),
            "denied" => Ok(Self::Denied),
            other => Err(PolicyError::UnknownAuditOutcome(other.to_owned())),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenialReason {
    MissingToken,
    MalformedToken,
    InvalidToken,
    RevokedToken,
    UnknownPrincipal,
    SpaceNotInTokenScope,
    OperationNotInTokenScope,
    NoSpaceMembership,
    InsufficientRole,
    NotAUser,
    NotAnAdmin,
    UnknownRole,
}

impl DenialReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingToken => "missing_token",
            Self::MalformedToken => "malformed_token",
            Self::InvalidToken => "invalid_token",
            Self::RevokedToken => "revoked_token",
            Self::UnknownPrincipal => "unknown_principal",
            Self::SpaceNotInTokenScope => "space_not_in_token_scope",
            Self::OperationNotInTokenScope => "operation_not_in_token_scope",
            Self::NoSpaceMembership => "no_space_membership",
            Self::InsufficientRole => "insufficient_role",
            Self::NotAUser => "not_a_user",
            Self::NotAnAdmin => "not_an_admin",
            Self::UnknownRole => "unknown_role",
        }
    }
}

impl fmt::Display for DenialReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAuditEvent {
    pub token_id: Option<String>,
    pub principal_id: Option<String>,
    pub space_id: Option<SpaceId>,
    pub operation: Operation,
    pub target_path: Option<String>,
    pub outcome: AuditOutcome,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEvent {
    pub audit_id: i64,
    pub occurred_at: String,
    pub token_id: Option<String>,
    pub principal_id: Option<String>,
    pub space_id: Option<String>,
    pub operation: Operation,
    pub target_path: Option<String>,
    pub outcome: AuditOutcome,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct AuditQuery {
    pub space_id: Option<SpaceId>,
    pub token_id: Option<String>,
    pub outcome: Option<AuditOutcome>,
    pub limit: Option<usize>,
}

/// Storage and enforcement contract for tokens, space ACLs, and audit logs.
pub trait PolicyStorage: Send + Sync {
    fn migrate(&self) -> BoxPolicyFuture<'_, ()>;

    fn upsert_principal<'a>(&'a self, principal: &'a Principal) -> BoxPolicyFuture<'a, ()>;

    fn get_principal<'a>(&'a self, principal_id: &'a str)
    -> BoxPolicyFuture<'a, Option<Principal>>;

    fn set_membership<'a>(
        &'a self,
        space_id: &'a SpaceId,
        principal_id: &'a str,
        role: SpaceRole,
    ) -> BoxPolicyFuture<'a, ()>;

    fn remove_membership<'a>(
        &'a self,
        space_id: &'a SpaceId,
        principal_id: &'a str,
    ) -> BoxPolicyFuture<'a, ()>;

    fn get_membership<'a>(
        &'a self,
        space_id: &'a SpaceId,
        principal_id: &'a str,
    ) -> BoxPolicyFuture<'a, Option<SpaceRole>>;

    /// Issues or replaces a token definition (clears any previous revocation).
    fn issue_token<'a>(&'a self, new_token: &'a NewToken) -> BoxPolicyFuture<'a, ()>;

    /// Syncs a declaratively configured token while preserving `revoked_at` if
    /// an operator previously revoked that `token_id`.
    fn sync_bootstrap_token<'a>(&'a self, new_token: &'a NewToken) -> BoxPolicyFuture<'a, ()>;

    /// Marks `token_id` revoked. Returns `true` if a token existed and is now revoked.
    fn revoke_token<'a>(&'a self, token_id: &'a str) -> BoxPolicyFuture<'a, bool>;

    fn get_token_metadata<'a>(
        &'a self,
        token_id: &'a str,
    ) -> BoxPolicyFuture<'a, Option<TokenMetadata>>;

    /// Authenticates a bearer secret. On failure, records a `denied` audit log entry.
    fn authenticate<'a>(
        &'a self,
        raw_token: Option<&'a str>,
        attempted_operation: Operation,
        attempted_space: Option<&'a SpaceId>,
        target_path: Option<&'a str>,
    ) -> BoxPolicyFuture<'a, AuthenticatedToken>;

    /// Verifies that `authenticated` may perform `operation` on `space_id` under
    /// both token scopes and space role ACL, recording the audit log entry.
    fn authorize_space<'a>(
        &'a self,
        authenticated: &'a AuthenticatedToken,
        space_id: &'a SpaceId,
        operation: Operation,
        target_path: Option<&'a str>,
    ) -> BoxPolicyFuture<'a, SpaceRole>;

    /// Resolves and authorizes a multi-space operation:
    /// - When `requested_spaces` is `Some(non_empty)`, EVERY requested space must be
    ///   authorized (otherwise returns `AccessDenied` and audits the denied space).
    /// - When `requested_spaces` is `None` or empty, returns the non-empty intersection
    ///   of `configured_spaces`, `authenticated.allowed_spaces`, and spaces where the
    ///   principal's role permits `operation`, recording an `allowed` audit entry per space.
    fn authorize_spaces<'a>(
        &'a self,
        authenticated: &'a AuthenticatedToken,
        requested_spaces: Option<&'a [SpaceId]>,
        configured_spaces: &'a [SpaceId],
        operation: Operation,
        target_summary: Option<&'a str>,
    ) -> BoxPolicyFuture<'a, Vec<SpaceId>>;

    fn record_audit<'a>(&'a self, event: &'a NewAuditEvent) -> BoxPolicyFuture<'a, ()>;

    /// Every principal, ordered by id.
    fn list_principals(&self) -> BoxPolicyFuture<'_, Vec<Principal>>;

    /// Deletes a principal with its memberships and revokes its tokens, in
    /// one transaction. Returns `false` if it did not exist.
    fn delete_principal<'a>(&'a self, principal_id: &'a str) -> BoxPolicyFuture<'a, bool>;

    /// Memberships, optionally of one space, ordered by space then principal.
    fn list_memberships<'a>(
        &'a self,
        space_id: Option<&'a SpaceId>,
    ) -> BoxPolicyFuture<'a, Vec<SpaceMembership>>;

    /// Removes every membership of a space; returns how many there were.
    fn remove_space_memberships<'a>(&'a self, space_id: &'a SpaceId) -> BoxPolicyFuture<'a, usize>;

    /// The user an agent works for, if any.
    fn acts_for<'a>(&'a self, agent_id: &'a str) -> BoxPolicyFuture<'a, Option<String>>;

    /// Lets an agent work for a user (or for nobody, with `None`).
    fn set_acts_for<'a>(
        &'a self,
        agent_id: &'a str,
        user_id: Option<&'a str>,
    ) -> BoxPolicyFuture<'a, ()>;

    /// Every agent that works for someone, and for whom.
    fn list_acts_for(&self) -> BoxPolicyFuture<'_, std::collections::BTreeMap<String, String>>;

    /// Renames a space in memberships and in the scopes of tokens that name
    /// it. The audit log keeps the old name, as history.
    fn rename_space<'a>(&'a self, old: &'a SpaceId, new: &'a SpaceId) -> BoxPolicyFuture<'a, ()>;

    /// Metadata of every token, revoked ones included, ordered by id.
    fn list_tokens(&self) -> BoxPolicyFuture<'_, Vec<TokenMetadata>>;

    /// Every role, `owner` first, then by name.
    fn list_roles(&self) -> BoxPolicyFuture<'_, Vec<RoleDefinition>>;

    fn get_role<'a>(&'a self, name: &'a SpaceRole) -> BoxPolicyFuture<'a, Option<RoleDefinition>>;

    /// Creates or replaces a role. The built-in `owner` cannot be changed.
    fn put_role<'a>(&'a self, role: &'a RoleDefinition) -> BoxPolicyFuture<'a, ()>;

    /// Removes a role nobody holds. Returns `false` if it did not exist.
    fn remove_role<'a>(&'a self, name: &'a SpaceRole) -> BoxPolicyFuture<'a, bool>;

    /// Authorizes a user's operation on their own data, outside any space
    /// (such as reminder settings): the token scope must include `operation`
    /// and the principal must be a user, not an agent. `administer` also
    /// needs an admin principal. Audited either way.
    fn authorize_personal<'a>(
        &'a self,
        authenticated: &'a AuthenticatedToken,
        operation: Operation,
        target_path: Option<&'a str>,
    ) -> BoxPolicyFuture<'a, ()> {
        Box::pin(async move {
            let denial = if !authenticated.allowed_operations.contains(&operation) {
                Some(DenialReason::OperationNotInTokenScope)
            } else if authenticated.principal.kind != PrincipalKind::User {
                Some(DenialReason::NotAUser)
            } else if operation == Operation::Administer && !authenticated.principal.admin {
                Some(DenialReason::NotAnAdmin)
            } else {
                None
            };
            self.record_audit(&NewAuditEvent {
                token_id: Some(authenticated.token_id.clone()),
                principal_id: Some(authenticated.principal.principal_id.clone()),
                space_id: None,
                operation,
                target_path: target_path.map(ToOwned::to_owned),
                outcome: if denial.is_some() {
                    AuditOutcome::Denied
                } else {
                    AuditOutcome::Allowed
                },
                reason: denial.map(|reason| reason.as_str().to_owned()),
            })
            .await?;
            match denial {
                Some(reason) => Err(PolicyError::access_denied(reason, None, operation)),
                None => Ok(()),
            }
        })
    }

    fn query_audit_log<'a>(&'a self, query: &'a AuditQuery)
    -> BoxPolicyFuture<'a, Vec<AuditEvent>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_are_names_and_grant_only_space_operations() {
        assert!(SpaceRole::new("reviewer").is_ok());
        for bad in ["", "Owner", "1st", "a b", "x/y"] {
            assert!(SpaceRole::new(bad).is_err(), "{bad:?}");
        }
        assert!(SpaceRole::owner().is_owner());
        let everything = RoleDefinition {
            name: SpaceRole::owner(),
            description: String::new(),
            operations: Operation::all(),
            builtin: true,
        };
        assert!(everything.allows(Operation::Read));
        assert!(!everything.allows(Operation::Administer));
        assert!(!everything.allows(Operation::ManageNotifications));
        assert!(!RoleDefinition::owner_operations().contains(&Operation::Administer));
    }

    #[test]
    fn token_hashing_and_validation_reject_short_or_malformed_inputs() {
        assert!(hash_token_secret("short").is_err());
        let digest = hash_token_secret("mem_secret_token_alpha_12345").unwrap();
        assert_eq!(digest.len(), 64);
        assert_eq!(
            normalize_token_hash(&digest.to_uppercase()).unwrap(),
            digest
        );
        assert!(constant_time_hash_eq(&digest, &digest));
        assert!(!constant_time_hash_eq(&digest, &"0".repeat(64)));
        assert!(normalize_token_hash("not-hex").is_err());
    }
}
