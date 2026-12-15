//! The admin API: one typed set of actions over the stored configuration
//! (spaces, models, reminder channels, ingest thresholds, git identity) and
//! over access (principals, memberships, tokens). REST and MCP both call
//! [`MemoryService::administer`]; only user principals marked admin, with
//! `administer` in their token scope, get through.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use memory_config::{Revision, SecretChange};
use memory_core::SpaceId;
use memory_ingest::IngestSettings;
use memory_llm::{LlmTask, ProviderConfig, ProviderKind, TaskRoute};
use memory_notify::{ChannelConfig, ChannelKind};
use memory_policy::{
    AuditEvent, AuditOutcome, AuditQuery, AuthenticatedToken, NewToken, Operation, Principal,
    PrincipalKind, SpaceMembership, SpaceRole, TokenMetadata, generate_token_secret,
};
use serde::{Deserialize, Serialize};

use crate::config::SpaceConfig;
use crate::error::ServerError;
use crate::service::MemoryService;
use crate::settings::{ServiceSettings, channel_secret_name, provider_secret_name};

const DEFAULT_HISTORY_LIMIT: usize = 50;
const DEFAULT_AUDIT_LIMIT: usize = 200;
const MAX_LIST_LIMIT: usize = 2000;

/// A new value for a stored secret, or its removal. Leaving the field out
/// keeps the secret as it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretUpdate {
    Set(String),
    Clear,
}

/// One change, as sent to `POST /v1/admin/actions` or the MCP `administer` tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum AdminAction {
    /// Adds a space (a git repository, created if missing) or changes its
    /// settings. A new space gets `owner` (default: the acting admin) as owner.
    PutSpace {
        space_id: SpaceId,
        /// Absolute path of the repository; only on creation (default:
        /// `spaces/<id>` in the state directory).
        #[serde(default)]
        path: Option<PathBuf>,
        #[serde(default)]
        sensitive: bool,
        #[serde(default)]
        owner_names: Vec<String>,
        #[serde(default)]
        owner: Option<String>,
    },
    /// Detaches a space and drops its memberships; the repository stays on disk.
    RemoveSpace {
        space_id: SpaceId,
    },
    PutPrincipal {
        principal_id: String,
        display_name: String,
        kind: PrincipalKind,
        #[serde(default)]
        admin: bool,
    },
    /// Deletes a principal, its memberships, and revokes its tokens.
    RemovePrincipal {
        principal_id: String,
    },
    SetMembership {
        space_id: SpaceId,
        principal_id: String,
        role: SpaceRole,
    },
    RemoveMembership {
        space_id: SpaceId,
        principal_id: String,
    },
    /// Creates a token; its secret is in the response and nowhere else.
    IssueToken {
        #[serde(default)]
        token_id: Option<String>,
        principal_id: String,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        spaces: BTreeSet<SpaceId>,
        /// Cover every space the principal is a member of, now and later.
        #[serde(default)]
        all_spaces: bool,
        operations: BTreeSet<Operation>,
    },
    RevokeToken {
        token_id: String,
    },
    PutModelProvider {
        name: String,
        kind: ProviderKind,
        #[serde(default)]
        base_url: Option<String>,
        #[serde(default)]
        timeout_seconds: Option<u64>,
        #[serde(default)]
        max_retries: Option<u32>,
        #[serde(default)]
        server_fallbacks: Option<bool>,
        #[serde(default)]
        api_key: Option<SecretUpdate>,
    },
    /// Removes a provider no task is routed to, with its API key.
    RemoveModelProvider {
        name: String,
    },
    /// Routes a task to a provider and model; `route: null` leaves it unrouted.
    RouteTask {
        task: LlmTask,
        #[serde(default)]
        route: Option<TaskRoute>,
    },
    PutChannel {
        name: String,
        kind: ChannelKind,
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        timeout_seconds: Option<u64>,
        #[serde(default)]
        bearer_token: Option<SecretUpdate>,
    },
    RemoveChannel {
        name: String,
    },
    SetReminderSchedule {
        #[serde(default)]
        tick_seconds: Option<u64>,
        #[serde(default)]
        max_attempts: Option<u32>,
        #[serde(default)]
        max_delivery_age_hours: Option<u32>,
    },
    SetIngestSettings {
        settings: IngestSettings,
    },
    SetCommitter {
        name: String,
        email: String,
    },
}

/// What an action did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminOutcome {
    pub summary: String,
    /// The configuration revision written, for configuration changes.
    #[serde(default)]
    pub revision: Option<i64>,
    /// A newly issued token; the secret is shown only here.
    #[serde(default)]
    pub issued_token: Option<IssuedToken>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssuedToken {
    pub token_id: String,
    pub secret: String,
}

/// Names the admin UI offers in its forms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminCatalog {
    pub operations: Vec<Operation>,
    pub roles: Vec<SpaceRole>,
    pub tasks: Vec<LlmTask>,
    pub provider_kinds: Vec<ProviderKind>,
    pub channel_kinds: Vec<ChannelKind>,
}

/// Everything an admin can change, in one read. Secrets appear only as the
/// names of those stored.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminOverview {
    pub revision: Revision,
    pub settings: ServiceSettings,
    pub stored_secrets: Vec<String>,
    pub principals: Vec<Principal>,
    pub memberships: Vec<SpaceMembership>,
    pub tokens: Vec<TokenMetadata>,
    /// Where new spaces go unless a path is given.
    pub spaces_dir: PathBuf,
    /// Configuration the server could not put to use when it started.
    pub problems: Vec<String>,
    pub catalog: AdminCatalog,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct AuditLogQueryParams {
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub space: Option<SpaceId>,
    #[serde(default)]
    pub outcome: Option<AuditOutcome>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct HistoryQueryParams {
    #[serde(default)]
    pub limit: Option<usize>,
}

fn invalid(message: impl Into<String>) -> ServerError {
    ServerError::BadRequest(message.into())
}

/// Ids of principals, tokens, providers and channels: short, lowercase,
/// safe in paths and URLs.
fn check_name(kind: &str, name: &str) -> Result<(), ServerError> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '-' | '_' | '.')
        })
        && !name.starts_with(['.', '-']);
    if valid {
        Ok(())
    } else {
        Err(invalid(format!(
            "{kind} `{name}`: use 1-64 lowercase letters, digits, `-`, `_` or `.`"
        )))
    }
}

fn check_ingest_settings(settings: &IngestSettings) -> Result<(), ServerError> {
    let fraction = |name: &str, value: f64| {
        if (0.0..=1.0).contains(&value) {
            Ok(())
        } else {
            Err(invalid(format!("ingest `{name}` must be between 0 and 1")))
        }
    };
    fraction("duplicate_similarity", settings.duplicate_similarity)?;
    fraction("related_similarity", settings.related_similarity)?;
    fraction("min_confidence", settings.min_confidence)?;
    if settings.max_part_chars == 0 || settings.max_parts == 0 || settings.max_source_bytes == 0 {
        return Err(invalid(
            "ingest size limits (`max_part_chars`, `max_parts`, `max_source_bytes`) must be positive",
        ));
    }
    Ok(())
}

impl MemoryService {
    /// Authenticates an admin and records the attempt in the audit log.
    async fn authorize_admin(
        &self,
        raw_token: Option<&str>,
        target: &str,
    ) -> Result<AuthenticatedToken, ServerError> {
        let authenticated = self
            .policy()
            .authenticate(raw_token, Operation::Administer, None, Some(target))
            .await?;
        self.policy()
            .authorize_personal(&authenticated, Operation::Administer, Some(target))
            .await?;
        Ok(authenticated)
    }

    pub async fn admin_overview(
        &self,
        raw_token: Option<&str>,
    ) -> Result<AdminOverview, ServerError> {
        self.authorize_admin(raw_token, "admin:overview").await?;
        let runtime = self.runtime();
        let stored_secrets = self.config_store.secrets().await?.into_keys().collect();
        Ok(AdminOverview {
            revision: runtime.revision.clone(),
            settings: runtime.settings.clone(),
            stored_secrets,
            principals: self.policy().list_principals().await?,
            memberships: self.policy().list_memberships(None).await?,
            tokens: self.policy().list_tokens().await?,
            spaces_dir: self.paths.spaces_dir.clone(),
            problems: runtime.problems.clone(),
            catalog: AdminCatalog {
                operations: Operation::all().into_iter().collect(),
                roles: vec![
                    SpaceRole::Owner,
                    SpaceRole::Editor,
                    SpaceRole::Reader,
                    SpaceRole::AgentOnly,
                ],
                tasks: LlmTask::ALL.to_vec(),
                provider_kinds: vec![
                    ProviderKind::Anthropic,
                    ProviderKind::OpenaiCompatible,
                    ProviderKind::Hashing,
                ],
                channel_kinds: vec![ChannelKind::Log, ChannelKind::Webhook],
            },
        })
    }

    /// Configuration revisions, newest first.
    pub async fn admin_history(
        &self,
        raw_token: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Vec<Revision>, ServerError> {
        self.authorize_admin(raw_token, "admin:history").await?;
        let limit = limit
            .unwrap_or(DEFAULT_HISTORY_LIMIT)
            .clamp(1, MAX_LIST_LIMIT);
        Ok(self.config_store.history(limit).await?)
    }

    /// The security audit log, newest first.
    pub async fn admin_audit_log(
        &self,
        raw_token: Option<&str>,
        params: AuditLogQueryParams,
    ) -> Result<Vec<AuditEvent>, ServerError> {
        self.authorize_admin(raw_token, "admin:audit").await?;
        let mut events = self
            .policy()
            .query_audit_log(&AuditQuery {
                space_id: params.space,
                token_id: None,
                outcome: params.outcome,
                limit: Some(
                    params
                        .limit
                        .unwrap_or(DEFAULT_AUDIT_LIMIT)
                        .clamp(1, MAX_LIST_LIMIT),
                ),
            })
            .await?;
        events.reverse();
        Ok(events)
    }

    pub async fn administer(
        &self,
        raw_token: Option<&str>,
        action: AdminAction,
    ) -> Result<AdminOutcome, ServerError> {
        let target = action_target(&action);
        let actor = self.authorize_admin(raw_token, &target).await?;
        let actor_id = actor.principal.principal_id.clone();
        match action {
            AdminAction::PutSpace {
                space_id,
                path,
                sensitive,
                owner_names,
                owner,
            } => {
                let existing = self.runtime().settings.space(space_id.as_str()).cloned();
                let owner_names: Vec<String> = owner_names
                    .into_iter()
                    .map(|name| name.trim().to_owned())
                    .filter(|name| !name.is_empty())
                    .collect();
                if let Some(existing) = &existing {
                    if path.as_ref().is_some_and(|path| *path != existing.path) {
                        return Err(invalid(format!(
                            "space `{space_id}` stays at `{}`; remove it and add it again to move it",
                            existing.path.display()
                        )));
                    }
                    let summary = format!("Change space `{space_id}`");
                    let revision = self
                        .reconfigure(&actor_id, &summary, BTreeMap::new(), |settings| {
                            let space = settings
                                .spaces
                                .iter_mut()
                                .find(|space| space.id == space_id)
                                .expect("space present in the snapshot");
                            space.sensitive = sensitive;
                            space.owner_names = owner_names;
                            Ok(())
                        })
                        .await?;
                    return Ok(config_outcome(summary, revision));
                }

                let owner = owner.unwrap_or_else(|| actor_id.clone());
                if self.policy().get_principal(&owner).await?.is_none() {
                    return Err(invalid(format!("principal `{owner}` does not exist")));
                }
                let path = path.unwrap_or_else(|| self.paths.spaces_dir.join(space_id.as_str()));
                let summary = format!("Add space `{space_id}` at `{}`", path.display());
                let new_space = SpaceConfig {
                    id: space_id.clone(),
                    path,
                    sensitive,
                    owner_names,
                };
                let revision = self
                    .reconfigure(&actor_id, &summary, BTreeMap::new(), |settings| {
                        settings.spaces.push(new_space);
                        Ok(())
                    })
                    .await?;
                self.policy()
                    .set_membership(&space_id, &owner, SpaceRole::Owner)
                    .await?;
                Ok(config_outcome(
                    format!("{summary}, owned by `{owner}`"),
                    revision,
                ))
            }

            AdminAction::RemoveSpace { space_id } => {
                if self.runtime().settings.space(space_id.as_str()).is_none() {
                    return Err(ServerError::NotFound(format!(
                        "space `{space_id}` is not configured"
                    )));
                }
                let summary = format!("Remove space `{space_id}` (its repository is kept)");
                let revision = self
                    .reconfigure(&actor_id, &summary, BTreeMap::new(), |settings| {
                        settings.spaces.retain(|space| space.id != space_id);
                        Ok(())
                    })
                    .await?;
                self.policy().remove_space_memberships(&space_id).await?;
                Ok(config_outcome(summary, revision))
            }

            AdminAction::PutPrincipal {
                principal_id,
                display_name,
                kind,
                admin,
            } => {
                check_name("principal", &principal_id)?;
                let display_name = display_name.trim().to_owned();
                if display_name.is_empty() {
                    return Err(invalid("a principal needs a display name"));
                }
                if admin && kind != PrincipalKind::User {
                    return Err(invalid("only users can be admins"));
                }
                let existing = self.policy().get_principal(&principal_id).await?;
                let stays_admin = admin && kind == PrincipalKind::User;
                if existing.as_ref().is_some_and(|existing| existing.admin) && !stays_admin {
                    self.ensure_another_admin(&principal_id).await?;
                }
                self.policy()
                    .upsert_principal(
                        &Principal::new(&principal_id, display_name, kind).with_admin(admin),
                    )
                    .await?;
                Ok(access_outcome(format!(
                    "{} {kind} `{principal_id}`{}",
                    if existing.is_some() { "Update" } else { "Add" },
                    if admin { " (admin)" } else { "" }
                )))
            }

            AdminAction::RemovePrincipal { principal_id } => {
                if principal_id == actor_id {
                    return Err(ServerError::Conflict(
                        "you cannot remove yourself; ask another admin".to_owned(),
                    ));
                }
                let Some(existing) = self.policy().get_principal(&principal_id).await? else {
                    return Err(ServerError::NotFound(format!(
                        "principal `{principal_id}` does not exist"
                    )));
                };
                if existing.admin {
                    self.ensure_another_admin(&principal_id).await?;
                }
                self.policy().delete_principal(&principal_id).await?;
                Ok(access_outcome(format!(
                    "Remove `{principal_id}`, its memberships and tokens"
                )))
            }

            AdminAction::SetMembership {
                space_id,
                principal_id,
                role,
            } => {
                self.require_configured_space(&space_id)?;
                if self.policy().get_principal(&principal_id).await?.is_none() {
                    return Err(invalid(format!(
                        "principal `{principal_id}` does not exist"
                    )));
                }
                self.policy()
                    .set_membership(&space_id, &principal_id, role)
                    .await?;
                Ok(access_outcome(format!(
                    "Make `{principal_id}` {role} of `{space_id}`"
                )))
            }

            AdminAction::RemoveMembership {
                space_id,
                principal_id,
            } => {
                self.policy()
                    .remove_membership(&space_id, &principal_id)
                    .await?;
                Ok(access_outcome(format!(
                    "Remove `{principal_id}` from `{space_id}`"
                )))
            }

            AdminAction::IssueToken {
                token_id,
                principal_id,
                description,
                spaces,
                all_spaces,
                operations,
            } => {
                if self.policy().get_principal(&principal_id).await?.is_none() {
                    return Err(invalid(format!(
                        "principal `{principal_id}` does not exist"
                    )));
                }
                if operations.is_empty() {
                    return Err(invalid("a token needs at least one operation"));
                }
                if !all_spaces {
                    if spaces.is_empty() {
                        return Err(invalid("choose spaces for the token, or all spaces"));
                    }
                    for space_id in &spaces {
                        self.require_configured_space(space_id)?;
                    }
                }
                let secret = generate_token_secret()?;
                let token_id = match token_id {
                    Some(token_id) => token_id,
                    None => format!("{principal_id}-{}", &secret[4..12]),
                };
                check_name("token", &token_id)?;
                if let Some(existing) = self.policy().get_token_metadata(&token_id).await?
                    && !existing.is_revoked()
                {
                    return Err(ServerError::Conflict(format!(
                        "token `{token_id}` exists; revoke it first or pick another id"
                    )));
                }
                let mut token = NewToken::from_raw_secret(
                    &token_id,
                    &secret,
                    &principal_id,
                    if all_spaces { BTreeSet::new() } else { spaces },
                    operations,
                )?
                .with_all_spaces(all_spaces);
                if let Some(description) = description.filter(|text| !text.trim().is_empty()) {
                    token = token.with_description(description.trim());
                }
                self.policy().issue_token(&token).await?;
                Ok(AdminOutcome {
                    summary: format!("Issue token `{token_id}` for `{principal_id}`"),
                    revision: None,
                    issued_token: Some(IssuedToken { token_id, secret }),
                })
            }

            AdminAction::RevokeToken { token_id } => {
                if token_id == actor.token_id {
                    return Err(ServerError::Conflict(
                        "this is the token you are using; sign in with another one to revoke it"
                            .to_owned(),
                    ));
                }
                if !self.policy().revoke_token(&token_id).await? {
                    return Err(ServerError::NotFound(format!(
                        "token `{token_id}` does not exist"
                    )));
                }
                Ok(access_outcome(format!("Revoke token `{token_id}`")))
            }

            AdminAction::PutModelProvider {
                name,
                kind,
                base_url,
                timeout_seconds,
                max_retries,
                server_fallbacks,
                api_key,
            } => {
                check_name("provider", &name)?;
                let existing = self.runtime().settings.llm.providers.get(&name).cloned();
                let mut provider = existing
                    .clone()
                    .unwrap_or_else(|| ProviderConfig::new(kind));
                provider.kind = kind;
                provider.base_url = base_url.filter(|url| !url.trim().is_empty());
                if let Some(timeout_seconds) = timeout_seconds {
                    provider.timeout_seconds = timeout_seconds.max(1);
                }
                if let Some(max_retries) = max_retries {
                    provider.max_retries = max_retries;
                }
                if let Some(server_fallbacks) = server_fallbacks {
                    provider.server_fallbacks = server_fallbacks;
                }
                let secrets = secret_changes(provider_secret_name(&name), api_key);
                let summary = format!(
                    "{} model provider `{name}`",
                    if existing.is_some() { "Change" } else { "Add" }
                );
                let revision = self
                    .reconfigure(&actor_id, &summary, secrets, |settings| {
                        settings.llm.providers.insert(name, provider);
                        Ok(())
                    })
                    .await?;
                Ok(config_outcome(summary, revision))
            }

            AdminAction::RemoveModelProvider { name } => {
                let summary = format!("Remove model provider `{name}`");
                let secrets = BTreeMap::from([(provider_secret_name(&name), SecretChange::Remove)]);
                let revision = self
                    .reconfigure(&actor_id, &summary, secrets, |settings| {
                        let routed: Vec<_> = LlmTask::ALL
                            .into_iter()
                            .filter(|task| {
                                settings
                                    .llm
                                    .tasks
                                    .get(*task)
                                    .is_some_and(|route| route.provider == name)
                            })
                            .map(LlmTask::as_str)
                            .collect();
                        if !routed.is_empty() {
                            return Err(invalid(format!(
                                "provider `{name}` still serves {}; route those tasks elsewhere first",
                                routed.join(", ")
                            )));
                        }
                        if settings.llm.providers.remove(&name).is_none() {
                            return Err(ServerError::NotFound(format!(
                                "provider `{name}` does not exist"
                            )));
                        }
                        Ok(())
                    })
                    .await?;
                Ok(config_outcome(summary, revision))
            }

            AdminAction::RouteTask { task, route } => {
                let summary = match &route {
                    Some(route) => format!(
                        "Route `{task}` to `{}` model `{}`",
                        route.provider, route.model
                    ),
                    None => format!("Leave `{task}` unrouted"),
                };
                if let Some(route) = &route
                    && route.model.trim().is_empty()
                {
                    return Err(invalid("a route needs a model name"));
                }
                let revision = self
                    .reconfigure(&actor_id, &summary, BTreeMap::new(), |settings| {
                        settings.llm.tasks.set(task, route);
                        Ok(())
                    })
                    .await?;
                Ok(config_outcome(summary, revision))
            }

            AdminAction::PutChannel {
                name,
                kind,
                url,
                timeout_seconds,
                bearer_token,
            } => {
                check_name("channel", &name)?;
                let summary = format!(
                    "Set reminder channel `{name}` ({})",
                    channel_kind_name(kind)
                );
                let secrets = secret_changes(channel_secret_name(&name), bearer_token);
                let revision = self
                    .reconfigure(&actor_id, &summary, secrets, |settings| {
                        let existing = settings
                            .reminders
                            .channels
                            .iter()
                            .position(|channel| channel.name == name);
                        let previous =
                            existing.map(|index| settings.reminders.channels.remove(index));
                        let channel = ChannelConfig {
                            name,
                            kind,
                            url: url.filter(|url| !url.trim().is_empty()),
                            bearer_token_env: previous
                                .as_ref()
                                .and_then(|channel| channel.bearer_token_env.clone()),
                            bearer_token_file: previous
                                .as_ref()
                                .and_then(|channel| channel.bearer_token_file.clone()),
                            bearer_token: None,
                            timeout_seconds: timeout_seconds
                                .or(previous.as_ref().map(|channel| channel.timeout_seconds))
                                .unwrap_or(10)
                                .max(1),
                        };
                        settings.reminders.channels.push(channel);
                        settings
                            .reminders
                            .channels
                            .sort_by(|left, right| left.name.cmp(&right.name));
                        Ok(())
                    })
                    .await?;
                Ok(config_outcome(summary, revision))
            }

            AdminAction::RemoveChannel { name } => {
                let summary = format!("Remove reminder channel `{name}`");
                let secrets = BTreeMap::from([(channel_secret_name(&name), SecretChange::Remove)]);
                let revision = self
                    .reconfigure(&actor_id, &summary, secrets, |settings| {
                        let before = settings.reminders.channels.len();
                        settings
                            .reminders
                            .channels
                            .retain(|channel| channel.name != name);
                        if settings.reminders.channels.len() == before {
                            return Err(ServerError::NotFound(format!(
                                "channel `{name}` does not exist"
                            )));
                        }
                        Ok(())
                    })
                    .await?;
                Ok(config_outcome(summary, revision))
            }

            AdminAction::SetReminderSchedule {
                tick_seconds,
                max_attempts,
                max_delivery_age_hours,
            } => {
                let summary = "Change the reminder schedule".to_owned();
                let revision = self
                    .reconfigure(&actor_id, &summary, BTreeMap::new(), |settings| {
                        let reminders = &mut settings.reminders;
                        if let Some(tick_seconds) = tick_seconds {
                            reminders.tick_seconds = tick_seconds;
                        }
                        if let Some(max_attempts) = max_attempts {
                            reminders.max_attempts = max_attempts;
                        }
                        if let Some(max_delivery_age_hours) = max_delivery_age_hours {
                            reminders.max_delivery_age_hours = max_delivery_age_hours;
                        }
                        Ok(())
                    })
                    .await?;
                Ok(config_outcome(summary, revision))
            }

            AdminAction::SetIngestSettings { settings: ingest } => {
                check_ingest_settings(&ingest)?;
                let summary = "Change ingestion settings".to_owned();
                let revision = self
                    .reconfigure(&actor_id, &summary, BTreeMap::new(), |settings| {
                        settings.ingest = ingest;
                        Ok(())
                    })
                    .await?;
                Ok(config_outcome(summary, revision))
            }

            AdminAction::SetCommitter { name, email } => {
                let summary = format!("Commit to git as `{} <{}>`", name.trim(), email.trim());
                let revision = self
                    .reconfigure(&actor_id, &summary, BTreeMap::new(), |settings| {
                        settings.committer_name = name.trim().to_owned();
                        settings.committer_email = email.trim().to_owned();
                        Ok(())
                    })
                    .await?;
                Ok(config_outcome(summary, revision))
            }
        }
    }

    fn require_configured_space(&self, space_id: &SpaceId) -> Result<(), ServerError> {
        if self.runtime().settings.space(space_id.as_str()).is_some() {
            Ok(())
        } else {
            Err(invalid(format!("space `{space_id}` is not configured")))
        }
    }

    /// Refuses a change that would leave no admin user besides `principal_id`.
    async fn ensure_another_admin(&self, principal_id: &str) -> Result<(), ServerError> {
        let others = self
            .policy()
            .list_principals()
            .await?
            .into_iter()
            .any(|principal| {
                principal.admin
                    && principal.kind == PrincipalKind::User
                    && principal.principal_id != principal_id
            });
        if others {
            Ok(())
        } else {
            Err(ServerError::Conflict(format!(
                "`{principal_id}` is the last admin; make someone else admin first"
            )))
        }
    }
}

fn secret_changes(name: String, update: Option<SecretUpdate>) -> BTreeMap<String, SecretChange> {
    match update {
        Some(SecretUpdate::Set(value)) if !value.trim().is_empty() => {
            BTreeMap::from([(name, SecretChange::Set(value.trim().to_owned()))])
        }
        Some(SecretUpdate::Clear) => BTreeMap::from([(name, SecretChange::Remove)]),
        _ => BTreeMap::new(),
    }
}

fn channel_kind_name(kind: ChannelKind) -> &'static str {
    match kind {
        ChannelKind::Log => "log",
        ChannelKind::Webhook => "webhook",
    }
}

fn config_outcome(summary: String, revision: Revision) -> AdminOutcome {
    AdminOutcome {
        summary,
        revision: Some(revision.revision),
        issued_token: None,
    }
}

fn access_outcome(summary: String) -> AdminOutcome {
    AdminOutcome {
        summary,
        revision: None,
        issued_token: None,
    }
}

/// A short description of the action for the audit log (never a secret).
fn action_target(action: &AdminAction) -> String {
    let detail = match action {
        AdminAction::PutSpace { space_id, .. } | AdminAction::RemoveSpace { space_id } => {
            space_id.to_string()
        }
        AdminAction::PutPrincipal { principal_id, .. }
        | AdminAction::RemovePrincipal { principal_id } => principal_id.clone(),
        AdminAction::SetMembership {
            space_id,
            principal_id,
            ..
        }
        | AdminAction::RemoveMembership {
            space_id,
            principal_id,
        } => format!("{space_id}/{principal_id}"),
        AdminAction::IssueToken { principal_id, .. } => principal_id.clone(),
        AdminAction::RevokeToken { token_id } => token_id.clone(),
        AdminAction::PutModelProvider { name, .. }
        | AdminAction::RemoveModelProvider { name }
        | AdminAction::PutChannel { name, .. }
        | AdminAction::RemoveChannel { name } => name.clone(),
        AdminAction::RouteTask { task, .. } => task.to_string(),
        AdminAction::SetReminderSchedule { .. }
        | AdminAction::SetIngestSettings { .. }
        | AdminAction::SetCommitter { .. } => String::new(),
    };
    let name = serde_json::to_value(action)
        .ok()
        .and_then(|value| {
            value
                .get("action")
                .and_then(|name| name.as_str().map(str::to_owned))
        })
        .unwrap_or_default();
    if detail.is_empty() {
        format!("admin:{name}")
    } else {
        format!("admin:{name}:{detail}")
    }
}
