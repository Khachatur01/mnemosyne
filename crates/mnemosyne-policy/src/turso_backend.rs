use std::collections::BTreeSet;
use std::path::Path;

use chrono::{DateTime, Utc};
use mnemosyne_core::SpaceId;
use tokio::sync::Mutex;
use turso::{Builder, Connection, Database, Value};

use crate::error::PolicyError;
use crate::model::{
    AuditEvent, AuditOutcome, AuditQuery, AuthenticatedToken, BoxPolicyFuture, DenialReason,
    NewAuditEvent, NewToken, Operation, PolicyStorage, Principal, PrincipalKind, RoleDefinition,
    SpaceMembership, SpaceRole, TokenMetadata, constant_time_hash_eq, hash_token_secret,
};

const MIGRATIONS: &[(i64, &str)] = &[
    (
        2,
        include_str!("../../../migrations/0002_policy_and_audit.sql"),
    ),
    (
        4,
        include_str!("../../../migrations/0004_admin_and_token_scope.sql"),
    ),
    (6, include_str!("../../../migrations/0006_roles.sql")),
    (
        9,
        include_str!("../../../migrations/0009_agents_act_for.sql"),
    ),
];

/// Turso-backed store for principals, space ACLs, hashed tokens, and audit logs.
pub struct TursoPolicyStore {
    _database: Option<Database>,
    connection: Mutex<Connection>,
}

impl TursoPolicyStore {
    pub async fn open(path: &Path) -> Result<Self, PolicyError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let path_text = path.to_string_lossy().into_owned();
        let database = Builder::new_local(&path_text).build().await?;
        let connection = database.connect()?;
        Ok(Self {
            _database: Some(database),
            connection: Mutex::new(connection),
        })
    }

    pub async fn open_in_memory() -> Result<Self, PolicyError> {
        let database = Builder::new_local(":memory:").build().await?;
        let connection = database.connect()?;
        Ok(Self {
            _database: Some(database),
            connection: Mutex::new(connection),
        })
    }

    /// Creates a policy store sharing an already-opened [`turso::Database`].
    pub fn connect_from(database: &Database) -> Result<Self, PolicyError> {
        let connection = database.connect()?;
        Ok(Self {
            _database: None,
            connection: Mutex::new(connection),
        })
    }

    async fn migrate_inner(&self) -> Result<(), PolicyError> {
        let connection = self.connection.lock().await;
        connection
            .execute(
                "CREATE TABLE IF NOT EXISTS schema_migrations (
                    version INTEGER PRIMARY KEY,
                    applied_at TEXT NOT NULL
                )",
                (),
            )
            .await?;

        for &(version, sql) in MIGRATIONS {
            let mut rows = connection
                .query(
                    "SELECT version FROM schema_migrations WHERE version = ?1",
                    [Value::Integer(version)],
                )
                .await?;
            if rows.next().await?.is_some() {
                continue;
            }

            execute_sql_script(&connection, sql).await?;
            let now = Utc::now().to_rfc3339();
            connection
                .execute(
                    "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
                    [Value::Integer(version), Value::Text(now)],
                )
                .await?;
        }
        Ok(())
    }

    async fn insert_audit_locked(
        connection: &Connection,
        event: &NewAuditEvent,
    ) -> Result<(), PolicyError> {
        let occurred_at = Utc::now().to_rfc3339();
        let space_text = event.space_id.as_ref().map(|space| space.as_str());
        connection
            .execute(
                "INSERT INTO audit_log (
                    occurred_at, token_id, principal_id, space_id,
                    operation, target_path, outcome, reason
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                [
                    Value::Text(occurred_at),
                    optional_text(event.token_id.as_deref()),
                    optional_text(event.principal_id.as_deref()),
                    optional_text(space_text),
                    Value::Text(event.operation.as_str().to_owned()),
                    optional_text(event.target_path.as_deref()),
                    Value::Text(event.outcome.as_str().to_owned()),
                    optional_text(event.reason.as_deref()),
                ],
            )
            .await?;
        Ok(())
    }

    async fn get_principal_locked(
        connection: &Connection,
        principal_id: &str,
    ) -> Result<Option<Principal>, PolicyError> {
        let mut rows = connection
            .query(
                "SELECT principal_id, display_name, principal_kind, is_admin
                 FROM principals WHERE principal_id = ?1",
                [Value::Text(principal_id.to_owned())],
            )
            .await?;
        let Some(row) = rows.next().await? else {
            return Ok(None);
        };
        let id: String = row.get(0)?;
        let display_name: String = row.get(1)?;
        let kind_raw: String = row.get(2)?;
        let kind: PrincipalKind = kind_raw.parse()?;
        Ok(Some(Principal {
            principal_id: id,
            display_name,
            kind,
            admin: row.get::<i64>(3)? != 0,
        }))
    }

    async fn get_membership_locked(
        connection: &Connection,
        space_id: &SpaceId,
        principal_id: &str,
    ) -> Result<Option<SpaceRole>, PolicyError> {
        let mut rows = connection
            .query(
                "SELECT role FROM space_memberships
                 WHERE space_id = ?1 AND principal_id = ?2",
                [
                    Value::Text(space_id.as_str().to_owned()),
                    Value::Text(principal_id.to_owned()),
                ],
            )
            .await?;
        let Some(row) = rows.next().await? else {
            return Ok(None);
        };
        let role_raw: String = row.get(0)?;
        Ok(Some(role_raw.parse()?))
    }

    async fn get_role_locked(
        connection: &Connection,
        name: &SpaceRole,
    ) -> Result<Option<RoleDefinition>, PolicyError> {
        let mut rows = connection
            .query(
                "SELECT name, description, operations_json, builtin FROM roles WHERE name = ?1",
                [Value::Text(name.as_str().to_owned())],
            )
            .await?;
        match rows.next().await? {
            Some(row) => Ok(Some(role_from_row(&row)?)),
            None => Ok(None),
        }
    }

    async fn check_single_space_locked(
        connection: &Connection,
        authenticated: &AuthenticatedToken,
        space_id: &SpaceId,
        operation: Operation,
    ) -> Result<SpaceRole, DenialReason> {
        if !authenticated.allowed_operations.contains(&operation) {
            return Err(DenialReason::OperationNotInTokenScope);
        }
        if !authenticated.covers_space(space_id) {
            return Err(DenialReason::SpaceNotInTokenScope);
        }
        let role = match Self::get_membership_locked(
            connection,
            space_id,
            &authenticated.principal.principal_id,
        )
        .await
        {
            Ok(Some(role)) => role,
            _ => return Err(DenialReason::NoSpaceMembership),
        };
        match Self::get_role_locked(connection, &role).await {
            Ok(Some(definition)) if definition.allows(operation) => Ok(role),
            Ok(Some(_)) => Err(DenialReason::InsufficientRole),
            _ => Err(DenialReason::UnknownRole),
        }
    }
}

fn role_from_row(row: &turso::Row) -> Result<RoleDefinition, PolicyError> {
    let name: String = row.get(0)?;
    let operations_json: String = row.get(2)?;
    Ok(RoleDefinition {
        name: SpaceRole::new(&name)?,
        description: row.get(1)?,
        operations: serde_json::from_str(&operations_json)?,
        builtin: row.get::<i64>(3)? != 0,
    })
}

fn optional_text(value: Option<&str>) -> Value {
    match value {
        Some(text) => Value::Text(text.to_owned()),
        None => Value::Null,
    }
}

fn parse_timestamp(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw)
        .map(|parsed| parsed.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

async fn execute_sql_script(connection: &Connection, script: &str) -> Result<(), PolicyError> {
    let without_comments: String = script
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");

    for raw_statement in without_comments.split(';') {
        let statement = raw_statement.trim();
        if !statement.is_empty() {
            connection.execute(statement, ()).await?;
        }
    }
    Ok(())
}

impl PolicyStorage for TursoPolicyStore {
    fn migrate(&self) -> BoxPolicyFuture<'_, ()> {
        Box::pin(async move { self.migrate_inner().await })
    }

    fn upsert_principal<'a>(&'a self, principal: &'a Principal) -> BoxPolicyFuture<'a, ()> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let now = Utc::now().to_rfc3339();
            connection
                .execute(
                    "INSERT INTO principals (principal_id, display_name, principal_kind, created_at, is_admin)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(principal_id) DO UPDATE SET
                        display_name = excluded.display_name,
                        principal_kind = excluded.principal_kind,
                        is_admin = excluded.is_admin",
                    [
                        Value::Text(principal.principal_id.clone()),
                        Value::Text(principal.display_name.clone()),
                        Value::Text(principal.kind.as_str().to_owned()),
                        Value::Text(now),
                        Value::Integer(i64::from(principal.admin)),
                    ],
                )
                .await?;
            Ok(())
        })
    }

    fn get_principal<'a>(
        &'a self,
        principal_id: &'a str,
    ) -> BoxPolicyFuture<'a, Option<Principal>> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            Self::get_principal_locked(&connection, principal_id).await
        })
    }

    fn set_membership<'a>(
        &'a self,
        space_id: &'a SpaceId,
        principal_id: &'a str,
        role: SpaceRole,
    ) -> BoxPolicyFuture<'a, ()> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let now = Utc::now().to_rfc3339();
            connection
                .execute(
                    "INSERT INTO space_memberships (space_id, principal_id, role, granted_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(space_id, principal_id) DO UPDATE SET
                        role = excluded.role,
                        granted_at = excluded.granted_at",
                    [
                        Value::Text(space_id.as_str().to_owned()),
                        Value::Text(principal_id.to_owned()),
                        Value::Text(role.as_str().to_owned()),
                        Value::Text(now),
                    ],
                )
                .await?;
            Ok(())
        })
    }

    fn remove_membership<'a>(
        &'a self,
        space_id: &'a SpaceId,
        principal_id: &'a str,
    ) -> BoxPolicyFuture<'a, ()> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            connection
                .execute(
                    "DELETE FROM space_memberships WHERE space_id = ?1 AND principal_id = ?2",
                    [
                        Value::Text(space_id.as_str().to_owned()),
                        Value::Text(principal_id.to_owned()),
                    ],
                )
                .await?;
            Ok(())
        })
    }

    fn get_membership<'a>(
        &'a self,
        space_id: &'a SpaceId,
        principal_id: &'a str,
    ) -> BoxPolicyFuture<'a, Option<SpaceRole>> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            Self::get_membership_locked(&connection, space_id, principal_id).await
        })
    }

    fn issue_token<'a>(&'a self, new_token: &'a NewToken) -> BoxPolicyFuture<'a, ()> {
        Box::pin(async move {
            let spaces_json = serde_json::to_string(&new_token.allowed_spaces)?;
            let operations_json = serde_json::to_string(&new_token.allowed_operations)?;
            let now = Utc::now().to_rfc3339();
            let connection = self.connection.lock().await;
            connection
                .execute(
                    "INSERT INTO api_tokens (
                        token_id, token_hash, principal_id, description,
                        spaces_json, operations_json, created_at, revoked_at, all_spaces
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8)
                    ON CONFLICT(token_id) DO UPDATE SET
                        token_hash = excluded.token_hash,
                        principal_id = excluded.principal_id,
                        description = excluded.description,
                        spaces_json = excluded.spaces_json,
                        operations_json = excluded.operations_json,
                        all_spaces = excluded.all_spaces,
                        revoked_at = NULL",
                    [
                        Value::Text(new_token.token_id.clone()),
                        Value::Text(new_token.token_hash.clone()),
                        Value::Text(new_token.principal_id.clone()),
                        optional_text(new_token.description.as_deref()),
                        Value::Text(spaces_json),
                        Value::Text(operations_json),
                        Value::Text(now),
                        Value::Integer(i64::from(new_token.all_spaces)),
                    ],
                )
                .await?;
            Ok(())
        })
    }

    fn sync_bootstrap_token<'a>(&'a self, new_token: &'a NewToken) -> BoxPolicyFuture<'a, ()> {
        Box::pin(async move {
            let spaces_json = serde_json::to_string(&new_token.allowed_spaces)?;
            let operations_json = serde_json::to_string(&new_token.allowed_operations)?;
            let now = Utc::now().to_rfc3339();
            let connection = self.connection.lock().await;
            connection
                .execute(
                    "INSERT INTO api_tokens (
                        token_id, token_hash, principal_id, description,
                        spaces_json, operations_json, created_at, revoked_at, all_spaces
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8)
                    ON CONFLICT(token_id) DO UPDATE SET
                        token_hash = excluded.token_hash,
                        principal_id = excluded.principal_id,
                        description = excluded.description,
                        spaces_json = excluded.spaces_json,
                        operations_json = excluded.operations_json,
                        all_spaces = excluded.all_spaces",
                    [
                        Value::Text(new_token.token_id.clone()),
                        Value::Text(new_token.token_hash.clone()),
                        Value::Text(new_token.principal_id.clone()),
                        optional_text(new_token.description.as_deref()),
                        Value::Text(spaces_json),
                        Value::Text(operations_json),
                        Value::Text(now),
                        Value::Integer(i64::from(new_token.all_spaces)),
                    ],
                )
                .await?;
            Ok(())
        })
    }

    fn revoke_token<'a>(&'a self, token_id: &'a str) -> BoxPolicyFuture<'a, bool> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let now = Utc::now().to_rfc3339();
            let changed = connection
                .execute(
                    "UPDATE api_tokens
                     SET revoked_at = COALESCE(revoked_at, ?2)
                     WHERE token_id = ?1",
                    [Value::Text(token_id.to_owned()), Value::Text(now)],
                )
                .await?;
            Ok(changed > 0)
        })
    }

    fn get_token_metadata<'a>(
        &'a self,
        token_id: &'a str,
    ) -> BoxPolicyFuture<'a, Option<TokenMetadata>> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let mut rows = connection
                .query(
                    "SELECT token_id, principal_id, description, spaces_json,
                            operations_json, created_at, revoked_at, all_spaces
                     FROM api_tokens WHERE token_id = ?1",
                    [Value::Text(token_id.to_owned())],
                )
                .await?;
            let Some(row) = rows.next().await? else {
                return Ok(None);
            };
            let id: String = row.get(0)?;
            let principal_id: String = row.get(1)?;
            let description: Option<String> = row.get(2)?;
            let spaces_json: String = row.get(3)?;
            let operations_json: String = row.get(4)?;
            let created_at_raw: String = row.get(5)?;
            let revoked_at_raw: Option<String> = row.get(6)?;

            let allowed_spaces: BTreeSet<SpaceId> = serde_json::from_str(&spaces_json)?;
            let allowed_operations: BTreeSet<Operation> = serde_json::from_str(&operations_json)?;

            Ok(Some(TokenMetadata {
                token_id: id,
                principal_id,
                description,
                allowed_spaces,
                all_spaces: row.get::<i64>(7)? != 0,
                allowed_operations,
                created_at: parse_timestamp(&created_at_raw),
                revoked_at: revoked_at_raw.as_deref().map(parse_timestamp),
            }))
        })
    }

    fn authenticate<'a>(
        &'a self,
        raw_token: Option<&'a str>,
        attempted_operation: Operation,
        attempted_space: Option<&'a SpaceId>,
        target_path: Option<&'a str>,
    ) -> BoxPolicyFuture<'a, AuthenticatedToken> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let deny_and_log =
                |reason: DenialReason, token_id: Option<String>, principal_id: Option<String>| {
                    NewAuditEvent {
                        token_id,
                        principal_id,
                        space_id: attempted_space.cloned(),
                        operation: attempted_operation,
                        target_path: target_path.map(ToOwned::to_owned),
                        outcome: AuditOutcome::Denied,
                        reason: Some(reason.as_str().to_owned()),
                    }
                };

            let Some(secret) = raw_token.map(str::trim).filter(|text| !text.is_empty()) else {
                Self::insert_audit_locked(
                    &connection,
                    &deny_and_log(DenialReason::MissingToken, None, None),
                )
                .await?;
                return Err(PolicyError::Unauthenticated(DenialReason::MissingToken));
            };

            let candidate_hash = match hash_token_secret(secret) {
                Ok(digest) => digest,
                Err(_) => {
                    Self::insert_audit_locked(
                        &connection,
                        &deny_and_log(DenialReason::MalformedToken, None, None),
                    )
                    .await?;
                    return Err(PolicyError::Unauthenticated(DenialReason::MalformedToken));
                }
            };

            let mut rows = connection
                .query(
                    "SELECT token_id, token_hash, principal_id, spaces_json,
                            operations_json, revoked_at, all_spaces
                     FROM api_tokens WHERE token_hash = ?1",
                    [Value::Text(candidate_hash.clone())],
                )
                .await?;

            let Some(row) = rows.next().await? else {
                Self::insert_audit_locked(
                    &connection,
                    &deny_and_log(DenialReason::InvalidToken, None, None),
                )
                .await?;
                return Err(PolicyError::Unauthenticated(DenialReason::InvalidToken));
            };

            let token_id: String = row.get(0)?;
            let stored_hash: String = row.get(1)?;
            let principal_id: String = row.get(2)?;
            let spaces_json: String = row.get(3)?;
            let operations_json: String = row.get(4)?;
            let revoked_at: Option<String> = row.get(5)?;
            let all_spaces = row.get::<i64>(6)? != 0;

            if !constant_time_hash_eq(&stored_hash, &candidate_hash) {
                Self::insert_audit_locked(
                    &connection,
                    &deny_and_log(DenialReason::InvalidToken, None, None),
                )
                .await?;
                return Err(PolicyError::Unauthenticated(DenialReason::InvalidToken));
            }

            if revoked_at.is_some() {
                Self::insert_audit_locked(
                    &connection,
                    &deny_and_log(
                        DenialReason::RevokedToken,
                        Some(token_id),
                        Some(principal_id),
                    ),
                )
                .await?;
                return Err(PolicyError::Unauthenticated(DenialReason::RevokedToken));
            }

            let Some(principal) = Self::get_principal_locked(&connection, &principal_id).await?
            else {
                Self::insert_audit_locked(
                    &connection,
                    &deny_and_log(
                        DenialReason::UnknownPrincipal,
                        Some(token_id),
                        Some(principal_id),
                    ),
                )
                .await?;
                return Err(PolicyError::Unauthenticated(DenialReason::UnknownPrincipal));
            };

            let allowed_spaces: BTreeSet<SpaceId> = serde_json::from_str(&spaces_json)?;
            let allowed_operations: BTreeSet<Operation> = serde_json::from_str(&operations_json)?;

            Ok(AuthenticatedToken {
                token_id,
                principal,
                allowed_spaces,
                all_spaces,
                allowed_operations,
            })
        })
    }

    fn authorize_space<'a>(
        &'a self,
        authenticated: &'a AuthenticatedToken,
        space_id: &'a SpaceId,
        operation: Operation,
        target_path: Option<&'a str>,
    ) -> BoxPolicyFuture<'a, SpaceRole> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            match Self::check_single_space_locked(&connection, authenticated, space_id, operation)
                .await
            {
                Ok(role) => {
                    Self::insert_audit_locked(
                        &connection,
                        &NewAuditEvent {
                            token_id: Some(authenticated.token_id.clone()),
                            principal_id: Some(authenticated.principal.principal_id.clone()),
                            space_id: Some(space_id.clone()),
                            operation,
                            target_path: target_path.map(ToOwned::to_owned),
                            outcome: AuditOutcome::Allowed,
                            reason: None,
                        },
                    )
                    .await?;
                    Ok(role)
                }
                Err(reason) => {
                    Self::insert_audit_locked(
                        &connection,
                        &NewAuditEvent {
                            token_id: Some(authenticated.token_id.clone()),
                            principal_id: Some(authenticated.principal.principal_id.clone()),
                            space_id: Some(space_id.clone()),
                            operation,
                            target_path: target_path.map(ToOwned::to_owned),
                            outcome: AuditOutcome::Denied,
                            reason: Some(reason.as_str().to_owned()),
                        },
                    )
                    .await?;
                    Err(PolicyError::access_denied(
                        reason,
                        Some(space_id),
                        operation,
                    ))
                }
            }
        })
    }

    fn authorize_spaces<'a>(
        &'a self,
        authenticated: &'a AuthenticatedToken,
        requested_spaces: Option<&'a [SpaceId]>,
        configured_spaces: &'a [SpaceId],
        operation: Operation,
        target_summary: Option<&'a str>,
    ) -> BoxPolicyFuture<'a, Vec<SpaceId>> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            if !authenticated.allowed_operations.contains(&operation) {
                let first_space = requested_spaces.and_then(|spaces| spaces.first());
                Self::insert_audit_locked(
                    &connection,
                    &NewAuditEvent {
                        token_id: Some(authenticated.token_id.clone()),
                        principal_id: Some(authenticated.principal.principal_id.clone()),
                        space_id: first_space.cloned(),
                        operation,
                        target_path: target_summary.map(ToOwned::to_owned),
                        outcome: AuditOutcome::Denied,
                        reason: Some(DenialReason::OperationNotInTokenScope.as_str().to_owned()),
                    },
                )
                .await?;
                return Err(PolicyError::access_denied(
                    DenialReason::OperationNotInTokenScope,
                    first_space,
                    operation,
                ));
            }

            if let Some(explicit_spaces) = requested_spaces.filter(|spaces| !spaces.is_empty()) {
                let mut deduplicated = Vec::new();
                for space_id in explicit_spaces {
                    if !deduplicated.contains(space_id) {
                        deduplicated.push(space_id.clone());
                    }
                }

                // Validate all requested spaces up front so any unauthorized space
                // causes the entire request to fail closed without partial allowances.
                for space_id in &deduplicated {
                    if let Err(reason) = Self::check_single_space_locked(
                        &connection,
                        authenticated,
                        space_id,
                        operation,
                    )
                    .await
                    {
                        Self::insert_audit_locked(
                            &connection,
                            &NewAuditEvent {
                                token_id: Some(authenticated.token_id.clone()),
                                principal_id: Some(authenticated.principal.principal_id.clone()),
                                space_id: Some(space_id.clone()),
                                operation,
                                target_path: target_summary.map(ToOwned::to_owned),
                                outcome: AuditOutcome::Denied,
                                reason: Some(reason.as_str().to_owned()),
                            },
                        )
                        .await?;
                        return Err(PolicyError::access_denied(
                            reason,
                            Some(space_id),
                            operation,
                        ));
                    }
                }

                for space_id in &deduplicated {
                    Self::insert_audit_locked(
                        &connection,
                        &NewAuditEvent {
                            token_id: Some(authenticated.token_id.clone()),
                            principal_id: Some(authenticated.principal.principal_id.clone()),
                            space_id: Some(space_id.clone()),
                            operation,
                            target_path: target_summary.map(ToOwned::to_owned),
                            outcome: AuditOutcome::Allowed,
                            reason: None,
                        },
                    )
                    .await?;
                }
                return Ok(deduplicated);
            }

            // No explicit filter: resolve every configured space where both the
            // token scope and the principal's membership role permit `operation`.
            let mut permitted_spaces = Vec::new();
            for space_id in configured_spaces {
                if Self::check_single_space_locked(&connection, authenticated, space_id, operation)
                    .await
                    .is_ok()
                    && !permitted_spaces.contains(space_id)
                {
                    permitted_spaces.push(space_id.clone());
                }
            }

            if permitted_spaces.is_empty() {
                Self::insert_audit_locked(
                    &connection,
                    &NewAuditEvent {
                        token_id: Some(authenticated.token_id.clone()),
                        principal_id: Some(authenticated.principal.principal_id.clone()),
                        space_id: None,
                        operation,
                        target_path: target_summary.map(ToOwned::to_owned),
                        outcome: AuditOutcome::Denied,
                        reason: Some(DenialReason::NoSpaceMembership.as_str().to_owned()),
                    },
                )
                .await?;
                return Err(PolicyError::access_denied(
                    DenialReason::NoSpaceMembership,
                    None,
                    operation,
                ));
            }

            for space_id in &permitted_spaces {
                Self::insert_audit_locked(
                    &connection,
                    &NewAuditEvent {
                        token_id: Some(authenticated.token_id.clone()),
                        principal_id: Some(authenticated.principal.principal_id.clone()),
                        space_id: Some(space_id.clone()),
                        operation,
                        target_path: target_summary.map(ToOwned::to_owned),
                        outcome: AuditOutcome::Allowed,
                        reason: None,
                    },
                )
                .await?;
            }
            Ok(permitted_spaces)
        })
    }

    fn record_audit<'a>(&'a self, event: &'a NewAuditEvent) -> BoxPolicyFuture<'a, ()> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            Self::insert_audit_locked(&connection, event).await
        })
    }

    fn list_principals(&self) -> BoxPolicyFuture<'_, Vec<Principal>> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let mut rows = connection
                .query(
                    "SELECT principal_id, display_name, principal_kind, is_admin
                     FROM principals ORDER BY principal_id",
                    (),
                )
                .await?;
            let mut principals = Vec::new();
            while let Some(row) = rows.next().await? {
                let kind_raw: String = row.get(2)?;
                principals.push(Principal {
                    principal_id: row.get(0)?,
                    display_name: row.get(1)?,
                    kind: kind_raw.parse()?,
                    admin: row.get::<i64>(3)? != 0,
                });
            }
            Ok(principals)
        })
    }

    fn delete_principal<'a>(&'a self, principal_id: &'a str) -> BoxPolicyFuture<'a, bool> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let now = Utc::now().to_rfc3339();
            connection.execute("BEGIN", ()).await?;
            let outcome = async {
                connection
                    .execute(
                        "DELETE FROM space_memberships WHERE principal_id = ?1",
                        [Value::Text(principal_id.to_owned())],
                    )
                    .await?;
                connection
                    .execute(
                        "DELETE FROM agent_owners WHERE agent_id = ?1 OR user_id = ?1",
                        [Value::Text(principal_id.to_owned())],
                    )
                    .await?;
                connection
                    .execute(
                        "UPDATE api_tokens SET revoked_at = COALESCE(revoked_at, ?2)
                         WHERE principal_id = ?1",
                        [Value::Text(principal_id.to_owned()), Value::Text(now)],
                    )
                    .await?;
                let deleted = connection
                    .execute(
                        "DELETE FROM principals WHERE principal_id = ?1",
                        [Value::Text(principal_id.to_owned())],
                    )
                    .await?;
                Ok::<bool, PolicyError>(deleted > 0)
            }
            .await;
            match outcome {
                Ok(deleted) => {
                    connection.execute("COMMIT", ()).await?;
                    Ok(deleted)
                }
                Err(error) => {
                    connection.execute("ROLLBACK", ()).await?;
                    Err(error)
                }
            }
        })
    }

    fn list_memberships<'a>(
        &'a self,
        space_id: Option<&'a SpaceId>,
    ) -> BoxPolicyFuture<'a, Vec<SpaceMembership>> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let mut rows = match space_id {
                Some(space_id) => {
                    connection
                        .query(
                            "SELECT space_id, principal_id, role, granted_at
                             FROM space_memberships WHERE space_id = ?1
                             ORDER BY space_id, principal_id",
                            [Value::Text(space_id.as_str().to_owned())],
                        )
                        .await?
                }
                None => {
                    connection
                        .query(
                            "SELECT space_id, principal_id, role, granted_at
                             FROM space_memberships ORDER BY space_id, principal_id",
                            (),
                        )
                        .await?
                }
            };
            let mut memberships = Vec::new();
            while let Some(row) = rows.next().await? {
                let space_raw: String = row.get(0)?;
                let role_raw: String = row.get(2)?;
                let granted_raw: String = row.get(3)?;
                memberships.push(SpaceMembership {
                    space_id: SpaceId::new(&space_raw)?,
                    principal_id: row.get(1)?,
                    role: role_raw.parse()?,
                    granted_at: parse_timestamp(&granted_raw),
                });
            }
            Ok(memberships)
        })
    }

    fn remove_space_memberships<'a>(&'a self, space_id: &'a SpaceId) -> BoxPolicyFuture<'a, usize> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let removed = connection
                .execute(
                    "DELETE FROM space_memberships WHERE space_id = ?1",
                    [Value::Text(space_id.as_str().to_owned())],
                )
                .await?;
            Ok(removed as usize)
        })
    }

    fn acts_for<'a>(&'a self, agent_id: &'a str) -> BoxPolicyFuture<'a, Option<String>> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let mut rows = connection
                .query(
                    "SELECT user_id FROM agent_owners WHERE agent_id = ?1",
                    [Value::Text(agent_id.to_owned())],
                )
                .await?;
            Ok(match rows.next().await? {
                Some(row) => Some(row.get(0)?),
                None => None,
            })
        })
    }

    fn set_acts_for<'a>(
        &'a self,
        agent_id: &'a str,
        user_id: Option<&'a str>,
    ) -> BoxPolicyFuture<'a, ()> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            connection
                .execute(
                    "DELETE FROM agent_owners WHERE agent_id = ?1",
                    [Value::Text(agent_id.to_owned())],
                )
                .await?;
            if let Some(user_id) = user_id {
                connection
                    .execute(
                        "INSERT INTO agent_owners (agent_id, user_id) VALUES (?1, ?2)",
                        [
                            Value::Text(agent_id.to_owned()),
                            Value::Text(user_id.to_owned()),
                        ],
                    )
                    .await?;
            }
            Ok(())
        })
    }

    fn list_acts_for(&self) -> BoxPolicyFuture<'_, std::collections::BTreeMap<String, String>> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let mut rows = connection
                .query(
                    "SELECT agent_id, user_id FROM agent_owners ORDER BY agent_id",
                    (),
                )
                .await?;
            let mut owners = std::collections::BTreeMap::new();
            while let Some(row) = rows.next().await? {
                owners.insert(row.get::<String>(0)?, row.get::<String>(1)?);
            }
            Ok(owners)
        })
    }

    fn rename_space<'a>(&'a self, old: &'a SpaceId, new: &'a SpaceId) -> BoxPolicyFuture<'a, ()> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            connection
                .execute(
                    "UPDATE space_memberships SET space_id = ?2 WHERE space_id = ?1",
                    [
                        Value::Text(old.as_str().to_owned()),
                        Value::Text(new.as_str().to_owned()),
                    ],
                )
                .await?;
            let mut rows = connection
                .query("SELECT token_id, spaces_json FROM api_tokens", ())
                .await?;
            let mut renamed = Vec::new();
            while let Some(row) = rows.next().await? {
                let token_id: String = row.get(0)?;
                let mut spaces: Vec<SpaceId> = serde_json::from_str(&row.get::<String>(1)?)?;
                if spaces.contains(old) {
                    for space in &mut spaces {
                        if space == old {
                            *space = new.clone();
                        }
                    }
                    renamed.push((token_id, serde_json::to_string(&spaces)?));
                }
            }
            drop(rows);
            for (token_id, spaces_json) in renamed {
                connection
                    .execute(
                        "UPDATE api_tokens SET spaces_json = ?2 WHERE token_id = ?1",
                        [Value::Text(token_id), Value::Text(spaces_json)],
                    )
                    .await?;
            }
            Ok(())
        })
    }

    fn list_tokens(&self) -> BoxPolicyFuture<'_, Vec<TokenMetadata>> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let mut rows = connection
                .query(
                    "SELECT token_id, principal_id, description, spaces_json,
                            operations_json, created_at, revoked_at, all_spaces
                     FROM api_tokens ORDER BY token_id",
                    (),
                )
                .await?;
            let mut tokens = Vec::new();
            while let Some(row) = rows.next().await? {
                let spaces_json: String = row.get(3)?;
                let operations_json: String = row.get(4)?;
                let created_at_raw: String = row.get(5)?;
                let revoked_at_raw: Option<String> = row.get(6)?;
                tokens.push(TokenMetadata {
                    token_id: row.get(0)?,
                    principal_id: row.get(1)?,
                    description: row.get(2)?,
                    allowed_spaces: serde_json::from_str(&spaces_json)?,
                    all_spaces: row.get::<i64>(7)? != 0,
                    allowed_operations: serde_json::from_str(&operations_json)?,
                    created_at: parse_timestamp(&created_at_raw),
                    revoked_at: revoked_at_raw.as_deref().map(parse_timestamp),
                });
            }
            Ok(tokens)
        })
    }

    fn list_roles(&self) -> BoxPolicyFuture<'_, Vec<RoleDefinition>> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let mut rows = connection
                .query(
                    "SELECT name, description, operations_json, builtin FROM roles
                     ORDER BY builtin DESC, name",
                    (),
                )
                .await?;
            let mut roles = Vec::new();
            while let Some(row) = rows.next().await? {
                roles.push(role_from_row(&row)?);
            }
            Ok(roles)
        })
    }

    fn get_role<'a>(&'a self, name: &'a SpaceRole) -> BoxPolicyFuture<'a, Option<RoleDefinition>> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            Self::get_role_locked(&connection, name).await
        })
    }

    fn put_role<'a>(&'a self, role: &'a RoleDefinition) -> BoxPolicyFuture<'a, ()> {
        Box::pin(async move {
            if role.name.is_owner() {
                return Err(PolicyError::BuiltinRole(role.name.to_string()));
            }
            if role.operations.is_empty()
                || role
                    .operations
                    .iter()
                    .any(|operation| !operation.is_space_scoped())
            {
                return Err(PolicyError::InvalidRoleOperations(role.name.to_string()));
            }
            let connection = self.connection.lock().await;
            connection
                .execute(
                    "INSERT INTO roles (name, description, operations_json, builtin)
                     VALUES (?1, ?2, ?3, 0)
                     ON CONFLICT(name) DO UPDATE SET
                        description = excluded.description,
                        operations_json = excluded.operations_json",
                    [
                        Value::Text(role.name.to_string()),
                        Value::Text(role.description.clone()),
                        Value::Text(serde_json::to_string(&role.operations)?),
                    ],
                )
                .await?;
            Ok(())
        })
    }

    fn remove_role<'a>(&'a self, name: &'a SpaceRole) -> BoxPolicyFuture<'a, bool> {
        Box::pin(async move {
            if name.is_owner() {
                return Err(PolicyError::BuiltinRole(name.to_string()));
            }
            let connection = self.connection.lock().await;
            let mut rows = connection
                .query(
                    "SELECT COUNT(*) FROM space_memberships WHERE role = ?1",
                    [Value::Text(name.to_string())],
                )
                .await?;
            let holders = match rows.next().await? {
                Some(row) => row.get::<i64>(0)?,
                None => 0,
            };
            drop(rows);
            if holders > 0 {
                return Err(PolicyError::RoleInUse {
                    role: name.to_string(),
                    holders: usize::try_from(holders).unwrap_or(usize::MAX),
                });
            }
            let removed = connection
                .execute(
                    "DELETE FROM roles WHERE name = ?1",
                    [Value::Text(name.to_string())],
                )
                .await?;
            Ok(removed > 0)
        })
    }

    fn query_audit_log<'a>(
        &'a self,
        query: &'a AuditQuery,
    ) -> BoxPolicyFuture<'a, Vec<AuditEvent>> {
        Box::pin(async move {
            let connection = self.connection.lock().await;
            let mut rows = connection
                .query(
                    "SELECT audit_id, occurred_at, token_id, principal_id, space_id,
                            operation, target_path, outcome, reason
                     FROM audit_log
                     ORDER BY audit_id ASC",
                    (),
                )
                .await?;

            let mut events = Vec::new();
            while let Some(row) = rows.next().await? {
                let audit_id: i64 = row.get(0)?;
                let occurred_at: String = row.get(1)?;
                let token_id: Option<String> = row.get(2)?;
                let principal_id: Option<String> = row.get(3)?;
                let space_id: Option<String> = row.get(4)?;
                let operation_raw: String = row.get(5)?;
                let target_path: Option<String> = row.get(6)?;
                let outcome_raw: String = row.get(7)?;
                let reason: Option<String> = row.get(8)?;

                let operation: Operation = operation_raw.parse()?;
                let outcome: AuditOutcome = outcome_raw.parse()?;

                if let Some(expected_space) = &query.space_id
                    && space_id.as_deref() != Some(expected_space.as_str())
                {
                    continue;
                }
                if let Some(expected_token) = &query.token_id
                    && token_id.as_deref() != Some(expected_token.as_str())
                {
                    continue;
                }
                if let Some(expected_outcome) = query.outcome
                    && outcome != expected_outcome
                {
                    continue;
                }

                events.push(AuditEvent {
                    audit_id,
                    occurred_at,
                    token_id,
                    principal_id,
                    space_id,
                    operation,
                    target_path,
                    outcome,
                    reason,
                });
            }

            if let Some(limit) = query.limit
                && events.len() > limit
            {
                let start = events.len() - limit;
                events.drain(0..start);
            }
            Ok(events)
        })
    }
}
