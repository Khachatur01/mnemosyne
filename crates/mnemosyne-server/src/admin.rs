//! The admin API: one typed set of actions over the stored configuration
//! (spaces, entry types, models, reminder channels, ingest thresholds, git
//! identity) and over access (principals, memberships, tokens). REST and MCP
//! both call [`MnemosyneService::administer`]; only user principals marked
//! admin, with `administer` in their token scope, get through.
//!
//! Every action is parsed into a type that can only hold a valid shape: a
//! provider takes only the settings its adapter declares, a `log` channel no URL, a token
//! covers all spaces or a non-empty set, never both. What depends on other
//! state (the provider a route names, the principal a token is for) is
//! checked when the action runs.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
use std::path::PathBuf;

use mnemosyne_config::{Revision, SecretChange};
use mnemosyne_core::{
    ChannelName, EmailAddress, EntryType, EntryTypeName, HttpUrl, Line, PrincipalId, ProviderName,
    SpaceId, TokenId,
};
use mnemosyne_ingest::IngestSettings;
use mnemosyne_llm::{
    AdapterDescriptor, AdapterId, LlmTask, ProviderConfig, ReasoningEffort, Requirement, TaskRoute,
    adapter_descriptors, check_provider,
};
use mnemosyne_notify::{ChannelConfig, ChannelKind};
use mnemosyne_policy::{
    AuditEvent, AuditOutcome, AuditQuery, AuthenticatedToken, NewToken, Operation, Principal,
    PrincipalKind, RoleDefinition, SpaceMembership, SpaceRole, TokenMetadata,
    generate_token_secret,
};
use mnemosyne_store::EntryPath;
use serde::{Deserialize, Serialize};

use crate::api_types::DEFAULT_PAGE_SIZE;
use crate::config::SpaceConfig;
use crate::error::ServerError;
use crate::paging::{Page, PageInfo, PageOffset, PageSize};
use crate::service::MnemosyneService;
use crate::settings::{ServiceSettings, channel_secret_name, provider_secret_name};

const MAX_RETRIES: u32 = 10;
const DEFAULT_CHANNEL_TIMEOUT_SECONDS: u64 = 10;

/// A secret as sent to the server: one non-blank line. Its debug output
/// never shows the value.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SecretValue(String);

impl SecretValue {
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretValue(..)")
    }
}

impl TryFrom<String> for SecretValue {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            Err("a secret cannot be empty")
        } else if trimmed.contains(['\n', '\r']) {
            Err("a secret must be one line")
        } else {
            Ok(Self(trimmed.to_owned()))
        }
    }
}

impl From<SecretValue> for String {
    fn from(secret: SecretValue) -> Self {
        secret.0
    }
}

/// A new value for a stored secret, or its removal. Leaving the field out
/// keeps the secret as it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretUpdate {
    Set(SecretValue),
    Clear,
}

// ---------------------------------------------------------------------------
// Principals

/// A user, who may be an admin, or an agent, who never is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrincipalRole {
    User {
        admin: bool,
    },
    /// An agent, optionally working for one user: it may then manage that
    /// user's set reminders.
    Agent {
        acts_for: Option<PrincipalId>,
    },
}

impl PrincipalRole {
    fn kind(&self) -> PrincipalKind {
        match self {
            Self::User { .. } => PrincipalKind::User,
            Self::Agent { .. } => PrincipalKind::Agent,
        }
    }

    fn is_admin(&self) -> bool {
        matches!(self, Self::User { admin: true })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "PrincipalFields", into = "PrincipalFields")]
pub struct PrincipalSpec {
    pub principal_id: PrincipalId,
    pub display_name: Line,
    pub role: PrincipalRole,
}

/// The wire form of [`PrincipalSpec`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrincipalFields {
    pub principal_id: PrincipalId,
    pub display_name: Line,
    pub kind: PrincipalKind,
    #[serde(default)]
    pub admin: bool,
    /// Agents only: the user it works for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acts_for: Option<PrincipalId>,
}

impl TryFrom<PrincipalFields> for PrincipalSpec {
    type Error = &'static str;

    fn try_from(fields: PrincipalFields) -> Result<Self, Self::Error> {
        let role = match (fields.kind, fields.admin, fields.acts_for) {
            (PrincipalKind::User, _, Some(_)) => {
                return Err("only agents work for someone, not users");
            }
            (PrincipalKind::User, admin, None) => PrincipalRole::User { admin },
            (PrincipalKind::Agent, false, acts_for) => PrincipalRole::Agent { acts_for },
            (PrincipalKind::Agent, true, _) => return Err("only users can be admins, not agents"),
        };
        if let PrincipalRole::Agent {
            acts_for: Some(owner),
        } = &role
            && owner == &fields.principal_id
        {
            return Err("an agent cannot work for itself");
        }
        Ok(Self {
            principal_id: fields.principal_id,
            display_name: fields.display_name,
            role,
        })
    }
}

impl From<PrincipalSpec> for PrincipalFields {
    fn from(spec: PrincipalSpec) -> Self {
        Self {
            principal_id: spec.principal_id,
            display_name: spec.display_name,
            kind: spec.role.kind(),
            admin: spec.role.is_admin(),
            acts_for: match spec.role {
                PrincipalRole::Agent { acts_for } => acts_for,
                PrincipalRole::User { .. } => None,
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Tokens

/// Which spaces a token may be used in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenScope {
    /// Every space the principal is a member of, including later ones.
    AllSpaces,
    /// These spaces only; never empty.
    Spaces(BTreeSet<SpaceId>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "TokenFields", into = "TokenFields")]
pub struct TokenSpec {
    pub token_id: Option<TokenId>,
    pub principal_id: PrincipalId,
    pub description: Option<Line>,
    pub scope: TokenScope,
    /// Never empty.
    pub operations: BTreeSet<Operation>,
}

/// The wire form of [`TokenSpec`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenFields {
    #[serde(default)]
    pub token_id: Option<TokenId>,
    pub principal_id: PrincipalId,
    #[serde(default)]
    pub description: Option<Line>,
    #[serde(default)]
    pub spaces: BTreeSet<SpaceId>,
    #[serde(default)]
    pub all_spaces: bool,
    pub operations: BTreeSet<Operation>,
}

impl TryFrom<TokenFields> for TokenSpec {
    type Error = &'static str;

    fn try_from(fields: TokenFields) -> Result<Self, Self::Error> {
        let scope = match (fields.all_spaces, fields.spaces.is_empty()) {
            (true, true) => TokenScope::AllSpaces,
            (true, false) => return Err("give `spaces` or `all_spaces`, not both"),
            (false, false) => TokenScope::Spaces(fields.spaces),
            (false, true) => return Err("a token needs `spaces` or `all_spaces: true`"),
        };
        if fields.operations.is_empty() {
            return Err("a token needs at least one operation");
        }
        Ok(Self {
            token_id: fields.token_id,
            principal_id: fields.principal_id,
            description: fields.description,
            scope,
            operations: fields.operations,
        })
    }
}

impl From<TokenSpec> for TokenFields {
    fn from(spec: TokenSpec) -> Self {
        let (spaces, all_spaces) = match spec.scope {
            TokenScope::AllSpaces => (BTreeSet::new(), true),
            TokenScope::Spaces(spaces) => (spaces, false),
        };
        Self {
            token_id: spec.token_id,
            principal_id: spec.principal_id,
            description: spec.description,
            spaces,
            all_spaces,
            operations: spec.operations,
        }
    }
}

// ---------------------------------------------------------------------------
// Model providers

/// How long to wait for a provider's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerTimeout {
    After(NonZeroU64),
    /// As long as the model needs, for slow hardware.
    None,
}

/// Timeouts and retries for a provider reached over the network; unset
/// fields keep what is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Connection {
    pub timeout: Option<AnswerTimeout>,
    pub max_retries: Option<u32>,
}

/// A provider: the adapter that talks to it and the settings that adapter
/// takes. Parsing checks them against the adapter's own description, so a
/// setting the adapter does not understand is refused, whatever the adapter.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "ProviderFields", into = "ProviderFields")]
pub struct ProviderSpec {
    pub name: ProviderName,
    pub adapter: AdapterId,
    pub base_url: Option<HttpUrl>,
    pub connection: Connection,
    pub api_key: Option<SecretUpdate>,
    pub options: BTreeMap<String, bool>,
}

/// The wire form of [`ProviderSpec`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderFields {
    pub name: ProviderName,
    pub adapter: AdapterId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<HttpUrl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<NonZeroU64>,
    /// Wait for answers as long as the model needs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_timeout: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<SecretUpdate>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, bool>,
}

impl TryFrom<ProviderFields> for ProviderSpec {
    type Error = String;

    fn try_from(fields: ProviderFields) -> Result<Self, Self::Error> {
        let descriptor = fields.adapter.descriptor();
        check_provider(
            descriptor,
            fields.base_url.as_ref().map(HttpUrl::as_str),
            matches!(fields.api_key, Some(SecretUpdate::Set(_))),
            &fields.options,
        )?;
        let timeout = match (fields.timeout_seconds, fields.no_timeout) {
            (Some(_), true) => {
                return Err("give `timeout_seconds` or `no_timeout`, not both".to_owned());
            }
            (Some(seconds), false) => Some(AnswerTimeout::After(seconds)),
            (None, true) => Some(AnswerTimeout::None),
            (None, false) => None,
        };
        let connection = Connection {
            timeout,
            max_retries: fields.max_retries,
        };
        if !descriptor.networked && connection != Connection::default() {
            return Err(format!(
                "{} runs locally and takes no timeout or retries",
                descriptor.label
            ));
        }
        if fields
            .max_retries
            .is_some_and(|retries| retries > MAX_RETRIES)
        {
            return Err(format!("`max_retries` is at most {MAX_RETRIES}"));
        }
        Ok(Self {
            name: fields.name,
            adapter: fields.adapter,
            base_url: fields.base_url,
            connection,
            api_key: fields.api_key,
            options: fields.options,
        })
    }
}

impl From<ProviderSpec> for ProviderFields {
    fn from(spec: ProviderSpec) -> Self {
        Self {
            name: spec.name,
            adapter: spec.adapter,
            base_url: spec.base_url,
            timeout_seconds: match spec.connection.timeout {
                Some(AnswerTimeout::After(seconds)) => Some(seconds),
                _ => None,
            },
            no_timeout: spec.connection.timeout == Some(AnswerTimeout::None),
            max_retries: spec.connection.max_retries,
            api_key: spec.api_key,
            options: spec.options,
        }
    }
}

/// Which provider and model serve a task. Options the provider's adapter
/// does not support are refused when the route is saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteSpec {
    pub provider: ProviderName,
    pub model: Line,
    /// Chat tasks: the longest answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<NonZeroU32>,
    /// Chat tasks: how much reasoning the model may spend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Embeddings: the vector size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<NonZeroUsize>,
}

/// Entries to move from one space to another: at least one, each once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "MoveEntriesFields", into = "MoveEntriesFields")]
pub struct MoveEntries {
    from: SpaceId,
    to: SpaceId,
    paths: Vec<EntryPath>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MoveEntriesFields {
    from: SpaceId,
    to: SpaceId,
    paths: Vec<EntryPath>,
}

impl TryFrom<MoveEntriesFields> for MoveEntries {
    type Error = String;

    fn try_from(fields: MoveEntriesFields) -> Result<Self, Self::Error> {
        if fields.from == fields.to {
            return Err("`from` and `to` are the same space".to_owned());
        }
        if fields.paths.is_empty() {
            return Err("name at least one entry in `paths`".to_owned());
        }
        let mut paths = Vec::new();
        for path in fields.paths {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
        Ok(Self {
            from: fields.from,
            to: fields.to,
            paths,
        })
    }
}

impl From<MoveEntries> for MoveEntriesFields {
    fn from(spec: MoveEntries) -> Self {
        Self {
            from: spec.from,
            to: spec.to,
            paths: spec.paths,
        }
    }
}

/// A task's models in order: the first that answers serves it, the rest are
/// fallbacks. No models leaves the task unrouted; `embed` takes at most one,
/// since vectors from different models cannot be compared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "TaskRoutingFields", into = "TaskRoutingFields")]
pub struct TaskRouting {
    task: LlmTask,
    routes: Vec<RouteSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskRoutingFields {
    task: LlmTask,
    #[serde(default)]
    routes: Vec<RouteSpec>,
}

impl TryFrom<TaskRoutingFields> for TaskRouting {
    type Error = String;

    fn try_from(fields: TaskRoutingFields) -> Result<Self, Self::Error> {
        if fields.task.is_embed() && fields.routes.len() > 1 {
            return Err(format!(
                "`{}` takes one model: vectors from different models cannot be compared",
                fields.task
            ));
        }
        for (index, route) in fields.routes.iter().enumerate() {
            if fields.routes[..index]
                .iter()
                .any(|earlier| earlier.provider == route.provider && earlier.model == route.model)
            {
                return Err(format!(
                    "`{}` model `{}` is listed twice",
                    route.provider, route.model
                ));
            }
        }
        Ok(Self {
            task: fields.task,
            routes: fields.routes,
        })
    }
}

impl From<TaskRouting> for TaskRoutingFields {
    fn from(routing: TaskRouting) -> Self {
        Self {
            task: routing.task,
            routes: routing.routes,
        }
    }
}

impl From<RouteSpec> for TaskRoute {
    fn from(spec: RouteSpec) -> Self {
        let mut route = TaskRoute::new(spec.provider.as_str(), spec.model.as_str());
        route.max_output_tokens = spec.max_output_tokens.map(NonZeroU32::get);
        route.reasoning_effort = spec.reasoning_effort;
        route.dimensions = spec.dimensions.map(NonZeroUsize::get);
        route
    }
}

// ---------------------------------------------------------------------------
// Reminder channels

/// A channel with exactly the settings its kind understands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelSetup {
    /// Writes reminders to the server log; nothing to configure.
    Log,
    Webhook {
        url: HttpUrl,
        timeout_seconds: Option<NonZeroU64>,
        bearer_token: Option<SecretUpdate>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "ChannelFields", into = "ChannelFields")]
pub struct ChannelSpec {
    pub name: ChannelName,
    pub setup: ChannelSetup,
}

/// The wire form of [`ChannelSpec`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelFields {
    pub name: ChannelName,
    pub kind: ChannelKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<HttpUrl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<NonZeroU64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_token: Option<SecretUpdate>,
}

impl TryFrom<ChannelFields> for ChannelSpec {
    type Error = &'static str;

    fn try_from(fields: ChannelFields) -> Result<Self, Self::Error> {
        let setup = match fields.kind {
            ChannelKind::Log => {
                if fields.url.is_some()
                    || fields.timeout_seconds.is_some()
                    || fields.bearer_token.is_some()
                {
                    return Err("a `log` channel takes no URL, timeout or token");
                }
                ChannelSetup::Log
            }
            ChannelKind::Webhook => ChannelSetup::Webhook {
                url: fields.url.ok_or("a `webhook` channel needs a `url`")?,
                timeout_seconds: fields.timeout_seconds,
                bearer_token: fields.bearer_token,
            },
        };
        Ok(Self {
            name: fields.name,
            setup,
        })
    }
}

impl From<ChannelSpec> for ChannelFields {
    fn from(spec: ChannelSpec) -> Self {
        match spec.setup {
            ChannelSetup::Log => Self {
                name: spec.name,
                kind: ChannelKind::Log,
                url: None,
                timeout_seconds: None,
                bearer_token: None,
            },
            ChannelSetup::Webhook {
                url,
                timeout_seconds,
                bearer_token,
            } => Self {
                name: spec.name,
                kind: ChannelKind::Webhook,
                url: Some(url),
                timeout_seconds,
                bearer_token,
            },
        }
    }
}

/// New reminder scheduling values; at least one.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "ScheduleFields", into = "ScheduleFields")]
pub struct ScheduleChange(ScheduleFields);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleFields {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tick_seconds: Option<NonZeroU64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<NonZeroU32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_delivery_age_hours: Option<NonZeroU32>,
}

impl TryFrom<ScheduleFields> for ScheduleChange {
    type Error = &'static str;

    fn try_from(fields: ScheduleFields) -> Result<Self, Self::Error> {
        if fields.tick_seconds.is_none()
            && fields.max_attempts.is_none()
            && fields.max_delivery_age_hours.is_none()
        {
            return Err(
                "give at least one of `tick_seconds`, `max_attempts`, `max_delivery_age_hours`",
            );
        }
        Ok(Self(fields))
    }
}

impl From<ScheduleChange> for ScheduleFields {
    fn from(change: ScheduleChange) -> Self {
        change.0
    }
}

// ---------------------------------------------------------------------------
// Roles

/// A role an admin defines: a name, what it is for, and the space operations
/// it grants (at least one, and only operations inside a space).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "RoleFields", into = "RoleFields")]
pub struct RoleSpec(RoleFields);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleFields {
    pub name: SpaceRole,
    pub description: Line,
    pub operations: BTreeSet<Operation>,
}

impl TryFrom<RoleFields> for RoleSpec {
    type Error = String;

    fn try_from(fields: RoleFields) -> Result<Self, Self::Error> {
        if fields.name.is_owner() {
            return Err("`owner` is built in and grants every space operation".to_owned());
        }
        if fields.operations.is_empty() {
            return Err("a role needs at least one operation".to_owned());
        }
        if let Some(personal) = fields
            .operations
            .iter()
            .find(|operation| !operation.is_space_scoped())
        {
            return Err(format!(
                "`{personal}` is not an operation inside a space; grant it on tokens instead"
            ));
        }
        Ok(Self(fields))
    }
}

impl From<RoleSpec> for RoleFields {
    fn from(spec: RoleSpec) -> Self {
        spec.0
    }
}

// ---------------------------------------------------------------------------
// Actions

/// One change, as sent to `POST /v1/admin/actions` or the MCP `administer` tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum AdminAction {
    /// Adds a space (a git repository, created if missing) or changes its
    /// settings. A new space gets `owner` (default: the acting admin) as owner.
    PutSpace {
        space_id: SpaceId,
        /// The repository: absolute, or relative to the state directory
        /// (default `spaces/<id>`). On an existing space it re-points the
        /// space to another existing repository, keeping its members.
        #[serde(default)]
        path: Option<PathBuf>,
        /// Its text reaches only the `private_*` model routes.
        #[serde(default, alias = "sensitive")]
        private: bool,
        #[serde(default)]
        owner_names: Vec<Line>,
        #[serde(default)]
        owner: Option<PrincipalId>,
    },
    /// Detaches a space and drops its memberships; the repository stays on disk.
    RemoveSpace {
        space_id: SpaceId,
    },
    PutPrincipal(PrincipalSpec),
    /// Deletes a principal, its memberships, and revokes its tokens.
    RemovePrincipal {
        principal_id: PrincipalId,
    },
    SetMembership {
        space_id: SpaceId,
        principal_id: PrincipalId,
        role: SpaceRole,
    },
    RemoveMembership {
        space_id: SpaceId,
        principal_id: PrincipalId,
    },
    /// Creates a token; its secret is in the response and nowhere else.
    IssueToken(TokenSpec),
    RevokeToken {
        token_id: TokenId,
    },
    PutModelProvider(ProviderSpec),
    /// Removes a provider no task is routed to, with its API key.
    RemoveModelProvider {
        name: ProviderName,
    },
    /// Routes a task to models in order (fallbacks after the first); no
    /// `routes` leaves it unrouted.
    RouteTask(TaskRouting),
    PutChannel(ChannelSpec),
    RemoveChannel {
        name: ChannelName,
    },
    SetReminderSchedule(ScheduleChange),
    SetIngestSettings {
        settings: IngestSettings,
    },
    SetCommitter {
        name: Line,
        email: EmailAddress,
    },
    /// Moves entries to another space under the same paths, rewriting every
    /// link to them; their reminders follow them.
    MoveEntries(MoveEntries),
    /// Renames a space everywhere: links in every space, its folder,
    /// memberships, token scopes, reminders and configuration.
    RenameSpace {
        space_id: SpaceId,
        new_id: SpaceId,
    },
    /// Adds an entry type, or changes the one with that name.
    PutEntryType(EntryType),
    /// Removes an entry type (not the last one). Existing entries keep it,
    /// but new ones cannot use it and, without a type with due dates, they
    /// are no longer tracked or reminded.
    RemoveEntryType {
        name: EntryTypeName,
    },
    /// Adds or changes a role; `owner` is built in and fixed.
    PutRole(RoleSpec),
    /// Removes a role nobody holds.
    RemoveRole {
        name: SpaceRole,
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
#[derive(Debug, Clone, Serialize)]
pub struct AdminCatalog {
    /// Every operation, for tokens.
    pub operations: Vec<Operation>,
    /// Operations inside a space, for roles.
    pub space_operations: Vec<Operation>,
    pub tasks: Vec<LlmTask>,
    /// The provider adapters this build offers and what each takes.
    pub adapters: Vec<&'static AdapterDescriptor>,
    pub channel_kinds: Vec<ChannelKind>,
    pub reasoning_efforts: Vec<ReasoningEffort>,
}

/// Everything an admin can change, in one read. Secrets appear only as the
/// What a provider says it offers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderModels {
    pub provider: String,
    /// Model names as the provider gives them; a route may name others too.
    pub models: Vec<String>,
}

/// names of those stored.
#[derive(Debug, Clone, Serialize)]
pub struct AdminOverview {
    pub revision: Revision,
    pub settings: ServiceSettings,
    pub stored_secrets: Vec<String>,
    pub principals: Vec<Principal>,
    /// Agents that work for a user, and for whom.
    pub agent_owners: BTreeMap<String, String>,
    pub memberships: Vec<SpaceMembership>,
    pub tokens: Vec<TokenMetadata>,
    pub roles: Vec<RoleDefinition>,
    /// Where new spaces go unless a path is given.
    pub spaces_dir: PathBuf,
    /// Configuration the server could not put to use when it started.
    pub problems: Vec<String>,
    pub catalog: AdminCatalog,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditLogQueryParams {
    #[serde(default)]
    pub limit: Option<PageSize>,
    #[serde(default)]
    pub offset: Option<PageOffset>,
    #[serde(default)]
    pub space: Option<SpaceId>,
    #[serde(default)]
    pub outcome: Option<AuditOutcome>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryQueryParams {
    #[serde(default)]
    pub limit: Option<PageSize>,
    #[serde(default)]
    pub offset: Option<PageOffset>,
}

/// A page of configuration revisions, newest first.
#[derive(Debug, Clone, Serialize)]
pub struct HistoryPage {
    pub revisions: Vec<Revision>,
    pub page: PageInfo,
}

/// A page of the audit log, newest first.
#[derive(Debug, Clone, Serialize)]
pub struct AuditPage {
    pub events: Vec<AuditEvent>,
    pub page: PageInfo,
}

fn invalid(message: impl Into<String>) -> ServerError {
    ServerError::BadRequest(message.into())
}

impl MnemosyneService {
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
            agent_owners: self.policy().list_acts_for().await?,
            memberships: self.policy().list_memberships(None).await?,
            tokens: self.policy().list_tokens().await?,
            roles: self.policy().list_roles().await?,
            spaces_dir: self.paths.spaces_dir.clone(),
            problems: runtime.problems.clone(),
            catalog: AdminCatalog {
                operations: Operation::all().into_iter().collect(),
                space_operations: RoleDefinition::owner_operations().into_iter().collect(),
                tasks: LlmTask::ALL.to_vec(),
                adapters: adapter_descriptors(),
                channel_kinds: vec![ChannelKind::Log, ChannelKind::Webhook],
                reasoning_efforts: vec![
                    ReasoningEffort::Low,
                    ReasoningEffort::Medium,
                    ReasoningEffort::High,
                    ReasoningEffort::Max,
                ],
            },
        })
    }

    /// The models a configured provider offers, asked of the provider itself
    /// (with its stored key), so routes can be picked from a list.
    pub async fn provider_models(
        &self,
        raw_token: Option<&str>,
        provider: &ProviderName,
    ) -> Result<ProviderModels, ServerError> {
        self.authorize_admin(raw_token, &format!("admin:models:{provider}"))
            .await?;
        let settings = self
            .runtime()
            .settings
            .with_secrets(&self.config_store.secrets().await?);
        let config = settings
            .llm
            .providers
            .get(provider.as_str())
            .ok_or_else(|| ServerError::NotFound(format!("no model provider `{provider}`")))?;
        let models = config
            .adapter
            .adapter()
            .list_models(provider.as_str(), config)
            .await?;
        Ok(ProviderModels {
            provider: provider.to_string(),
            models,
        })
    }

    /// Configuration revisions, newest first.
    pub async fn admin_history(
        &self,
        raw_token: Option<&str>,
        query: HistoryQueryParams,
    ) -> Result<HistoryPage, ServerError> {
        self.authorize_admin(raw_token, "admin:history").await?;
        let page = Page::new(query.offset, query.limit, DEFAULT_PAGE_SIZE);
        let revisions = self.config_store.history(page.read_up_to()).await?;
        let (revisions, page) = page.cut(revisions);
        Ok(HistoryPage { revisions, page })
    }

    /// The security audit log, newest first.
    pub async fn admin_audit_log(
        &self,
        raw_token: Option<&str>,
        params: AuditLogQueryParams,
    ) -> Result<AuditPage, ServerError> {
        self.authorize_admin(raw_token, "admin:audit").await?;
        let page = Page::new(params.offset, params.limit, DEFAULT_PAGE_SIZE);
        let mut events = self
            .policy()
            .query_audit_log(&AuditQuery {
                space_id: params.space,
                token_id: None,
                outcome: params.outcome,
                limit: Some(page.read_up_to()),
            })
            .await?;
        events.reverse();
        let (events, page) = page.cut(events);
        Ok(AuditPage { events, page })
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
                private,
                owner_names,
                owner,
            } => {
                let owner_names: Vec<String> = owner_names.into_iter().map(String::from).collect();
                let path = path.map(|path| self.paths.portable(&path));
                if let Some(existing) = self.runtime().settings.space(space_id.as_str()).cloned() {
                    // Re-pointing a space (its repository moved) keeps its members,
                    // but only onto a repository that exists: a typo must not
                    // quietly start an empty one.
                    let moved_to = path.filter(|path| *path != existing.path);
                    if let Some(new_path) = &moved_to
                        && !self.paths.resolve(new_path).join(".git").is_dir()
                    {
                        return Err(invalid(format!(
                            "no git repository at `{}`; to start a new space, add one with another id",
                            self.paths.resolve(new_path).display()
                        )));
                    }
                    if owner.is_some() {
                        return Err(invalid(format!(
                            "space `{space_id}` exists; change its members with `set_membership`"
                        )));
                    }
                    let summary = match &moved_to {
                        Some(new_path) => {
                            format!("Move space `{space_id}` to `{}`", new_path.display())
                        }
                        None => format!("Change space `{space_id}`"),
                    };
                    let revision = self
                        .reconfigure(&actor_id, &summary, BTreeMap::new(), |settings| {
                            let space = settings
                                .spaces
                                .iter_mut()
                                .find(|space| space.id == space_id)
                                .expect("space present in the snapshot");
                            space.private = private;
                            space.owner_names = owner_names;
                            if let Some(new_path) = moved_to {
                                space.path = new_path;
                            }
                            Ok(())
                        })
                        .await?;
                    return Ok(config_outcome(summary, revision));
                }

                let owner = owner.map(String::from).unwrap_or_else(|| actor_id.clone());
                self.require_principal(&owner).await?;
                let path = path.unwrap_or_else(|| PathBuf::from("spaces").join(space_id.as_str()));
                let summary = format!("Add space `{space_id}` at `{}`", path.display());
                let new_space = SpaceConfig {
                    id: space_id.clone(),
                    path,
                    private,
                    owner_names,
                };
                let revision = self
                    .reconfigure(&actor_id, &summary, BTreeMap::new(), |settings| {
                        settings.spaces.push(new_space);
                        Ok(())
                    })
                    .await?;
                self.policy()
                    .set_membership(&space_id, &owner, SpaceRole::owner())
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

            AdminAction::PutPrincipal(spec) => {
                let principal_id = spec.principal_id.to_string();
                let existing = self.policy().get_principal(&principal_id).await?;
                if existing.as_ref().is_some_and(|existing| existing.admin) && !spec.role.is_admin()
                {
                    self.ensure_another_admin(&principal_id).await?;
                }
                let acts_for = match &spec.role {
                    PrincipalRole::Agent { acts_for } => acts_for.as_ref().map(ToString::to_string),
                    PrincipalRole::User { .. } => None,
                };
                if let Some(owner) = &acts_for {
                    let owner_principal = self.require_principal(owner).await?;
                    if owner_principal.kind != PrincipalKind::User {
                        return Err(invalid(format!("`{owner}` is not a user")));
                    }
                }
                self.policy()
                    .upsert_principal(
                        &Principal::new(
                            &principal_id,
                            spec.display_name.as_str(),
                            spec.role.kind(),
                        )
                        .with_admin(spec.role.is_admin()),
                    )
                    .await?;
                if spec.role.kind() == PrincipalKind::Agent {
                    self.policy()
                        .set_acts_for(&principal_id, acts_for.as_deref())
                        .await?;
                }
                Ok(access_outcome(format!(
                    "{} {} `{principal_id}`{}{}",
                    if existing.is_some() { "Update" } else { "Add" },
                    spec.role.kind(),
                    if spec.role.is_admin() { " (admin)" } else { "" },
                    acts_for
                        .map(|owner| format!(", working for `{owner}`"))
                        .unwrap_or_default()
                )))
            }

            AdminAction::RemovePrincipal { principal_id } => {
                let principal_id = principal_id.to_string();
                if principal_id == actor_id {
                    return Err(ServerError::Conflict(
                        "you cannot remove yourself; ask another admin".to_owned(),
                    ));
                }
                let existing = self.require_principal(&principal_id).await?;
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
                let principal = self.require_principal(principal_id.as_str()).await?;
                if principal.kind == PrincipalKind::Agent && role.is_owner() {
                    return Err(invalid(
                        "agents cannot own spaces; give them `editor`, `reader` or `agent-only`",
                    ));
                }
                if self.policy().get_role(&role).await?.is_none() {
                    return Err(invalid(format!("role `{role}` does not exist")));
                }
                if !role.is_owner() {
                    self.ensure_another_owner(&space_id, principal_id.as_str())
                        .await?;
                }
                self.policy()
                    .set_membership(&space_id, principal_id.as_str(), role.clone())
                    .await?;
                Ok(access_outcome(format!(
                    "Make `{principal_id}` {role} of `{space_id}`"
                )))
            }

            AdminAction::RemoveMembership {
                space_id,
                principal_id,
            } => {
                if self
                    .policy()
                    .get_membership(&space_id, principal_id.as_str())
                    .await?
                    .is_none()
                {
                    return Err(ServerError::NotFound(format!(
                        "`{principal_id}` is not a member of `{space_id}`"
                    )));
                }
                self.ensure_another_owner(&space_id, principal_id.as_str())
                    .await?;
                self.policy()
                    .remove_membership(&space_id, principal_id.as_str())
                    .await?;
                Ok(access_outcome(format!(
                    "Remove `{principal_id}` from `{space_id}`"
                )))
            }

            AdminAction::IssueToken(spec) => self.issue_token(spec).await,

            AdminAction::RevokeToken { token_id } => {
                if token_id.as_str() == actor.token_id {
                    return Err(ServerError::Conflict(
                        "this is the token you are using; sign in with another one to revoke it"
                            .to_owned(),
                    ));
                }
                let Some(existing) = self.policy().get_token_metadata(token_id.as_str()).await?
                else {
                    return Err(ServerError::NotFound(format!(
                        "token `{token_id}` does not exist"
                    )));
                };
                if existing.is_revoked() {
                    return Err(ServerError::Conflict(format!(
                        "token `{token_id}` is already revoked"
                    )));
                }
                self.policy().revoke_token(token_id.as_str()).await?;
                Ok(access_outcome(format!("Revoke token `{token_id}`")))
            }

            AdminAction::PutModelProvider(spec) => {
                let name = spec.name.to_string();
                let descriptor = spec.adapter.descriptor();
                let existing = self.runtime().settings.llm.providers.get(&name).cloned();
                let mut provider = existing
                    .clone()
                    .filter(|provider| provider.adapter == spec.adapter)
                    .unwrap_or_else(|| ProviderConfig::new(spec.adapter.clone()));
                provider.base_url = spec.base_url.map(String::from);
                match spec.connection.timeout {
                    Some(AnswerTimeout::After(seconds)) => {
                        provider.timeout_seconds = Some(seconds.get());
                    }
                    Some(AnswerTimeout::None) => provider.timeout_seconds = None,
                    None => {}
                }
                if let Some(max_retries) = spec.connection.max_retries {
                    provider.max_retries = max_retries;
                }
                provider.options = spec.options;
                let api_key = if descriptor.api_key == Requirement::Unused {
                    Some(SecretUpdate::Clear)
                } else {
                    spec.api_key
                };
                let secrets = secret_changes(provider_secret_name(&name), api_key);
                let summary = format!(
                    "{} model provider `{name}` ({})",
                    if existing.is_some() { "Change" } else { "Add" },
                    descriptor.label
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
                let name = name.to_string();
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
                                    .routes(*task)
                                    .iter()
                                    .any(|route| route.provider == name)
                            })
                            .map(LlmTask::as_str)
                            .collect();
                        if !routed.is_empty() {
                            return Err(invalid(format!(
                                "provider `{name}` still serves {}; route those elsewhere first",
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

            AdminAction::RouteTask(TaskRouting { task, routes }) => {
                let named: Vec<String> = routes
                    .iter()
                    .map(|route| format!("`{}` model `{}`", route.provider, route.model))
                    .collect();
                let summary = if named.is_empty() {
                    format!("Leave `{task}` unrouted")
                } else {
                    format!("Route `{task}` to {}", named.join(", then "))
                };
                let revision = self
                    .reconfigure(&actor_id, &summary, BTreeMap::new(), |settings| {
                        settings
                            .llm
                            .tasks
                            .set(task, routes.into_iter().map(TaskRoute::from).collect())
                            .map_err(|error| invalid(error.to_string()))
                    })
                    .await?;
                Ok(config_outcome(summary, revision))
            }

            AdminAction::PutChannel(spec) => {
                let name = spec.name.to_string();
                let (kind, url, timeout_seconds, bearer_token) = match spec.setup {
                    ChannelSetup::Log => (ChannelKind::Log, None, None, Some(SecretUpdate::Clear)),
                    ChannelSetup::Webhook {
                        url,
                        timeout_seconds,
                        bearer_token,
                    } => (
                        ChannelKind::Webhook,
                        Some(String::from(url)),
                        timeout_seconds,
                        bearer_token,
                    ),
                };
                let summary = format!(
                    "Set reminder channel `{name}` ({})",
                    channel_kind_name(kind)
                );
                let secrets = secret_changes(channel_secret_name(&name), bearer_token);
                let revision = self
                    .reconfigure(&actor_id, &summary, secrets, |settings| {
                        let previous = settings
                            .reminders
                            .channels
                            .iter()
                            .position(|channel| channel.name == name)
                            .map(|index| settings.reminders.channels.remove(index));
                        let keeps_references = previous
                            .as_ref()
                            .is_some_and(|previous| previous.kind == ChannelKind::Webhook)
                            && kind == ChannelKind::Webhook;
                        let channel = ChannelConfig {
                            name,
                            kind,
                            url,
                            bearer_token_env: previous
                                .as_ref()
                                .filter(|_| keeps_references)
                                .and_then(|channel| channel.bearer_token_env.clone()),
                            bearer_token_file: previous
                                .as_ref()
                                .filter(|_| keeps_references)
                                .and_then(|channel| channel.bearer_token_file.clone()),
                            bearer_token: None,
                            timeout_seconds: timeout_seconds
                                .map(NonZeroU64::get)
                                .or(previous.as_ref().map(|channel| channel.timeout_seconds))
                                .unwrap_or(DEFAULT_CHANNEL_TIMEOUT_SECONDS),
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
                let name = name.to_string();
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

            AdminAction::SetReminderSchedule(change) => {
                let fields = ScheduleFields::from(change);
                let summary = "Change the reminder schedule".to_owned();
                let revision = self
                    .reconfigure(&actor_id, &summary, BTreeMap::new(), |settings| {
                        let reminders = &mut settings.reminders;
                        if let Some(tick_seconds) = fields.tick_seconds {
                            reminders.tick_seconds = tick_seconds;
                        }
                        if let Some(max_attempts) = fields.max_attempts {
                            reminders.max_attempts = max_attempts;
                        }
                        if let Some(max_delivery_age_hours) = fields.max_delivery_age_hours {
                            reminders.max_delivery_age_hours = max_delivery_age_hours;
                        }
                        Ok(())
                    })
                    .await?;
                Ok(config_outcome(summary, revision))
            }

            AdminAction::SetIngestSettings { settings: ingest } => {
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
                let summary = format!("Commit to git as `{name} <{}>`", email.as_str());
                let revision = self
                    .reconfigure(&actor_id, &summary, BTreeMap::new(), |settings| {
                        settings.committer_name = name;
                        settings.committer_email = email;
                        Ok(())
                    })
                    .await?;
                Ok(config_outcome(summary, revision))
            }

            AdminAction::MoveEntries(MoveEntries { from, to, paths }) => Ok(access_outcome(
                self.move_entries(&actor_id, &from, &to, &paths).await?,
            )),

            AdminAction::RenameSpace { space_id, new_id } => Ok(access_outcome(
                self.rename_space(&actor_id, &space_id, &new_id).await?,
            )),

            AdminAction::PutEntryType(entry_type) => {
                let summary = format!(
                    "Set entry type `{}` (folder `{}`)",
                    entry_type.name, entry_type.folder
                );
                let revision = self
                    .reconfigure(&actor_id, &summary, BTreeMap::new(), |settings| {
                        match settings
                            .entry_types
                            .iter_mut()
                            .find(|existing| existing.name == entry_type.name)
                        {
                            Some(existing) => *existing = entry_type,
                            None => settings.entry_types.push(entry_type),
                        }
                        Ok(())
                    })
                    .await?;
                Ok(config_outcome(summary, revision))
            }

            AdminAction::PutRole(spec) => {
                let fields = RoleFields::from(spec);
                let existing = self.policy().get_role(&fields.name).await?;
                self.policy()
                    .put_role(&RoleDefinition {
                        name: fields.name.clone(),
                        description: fields.description.to_string(),
                        operations: fields.operations,
                        builtin: false,
                    })
                    .await?;
                Ok(access_outcome(format!(
                    "{} role `{}`",
                    if existing.is_some() { "Change" } else { "Add" },
                    fields.name
                )))
            }

            AdminAction::RemoveRole { name } => {
                if !self.policy().remove_role(&name).await? {
                    return Err(ServerError::NotFound(format!(
                        "role `{name}` does not exist"
                    )));
                }
                Ok(access_outcome(format!("Remove role `{name}`")))
            }

            AdminAction::RemoveEntryType { name } => {
                let summary = format!("Remove entry type `{name}`");
                let revision = self
                    .reconfigure(&actor_id, &summary, BTreeMap::new(), |settings| {
                        let before = settings.entry_types.len();
                        settings
                            .entry_types
                            .retain(|existing| existing.name != name);
                        if settings.entry_types.len() == before {
                            return Err(ServerError::NotFound(format!(
                                "entry type `{name}` does not exist"
                            )));
                        }
                        Ok(())
                    })
                    .await?;
                Ok(config_outcome(summary, revision))
            }
        }
    }

    async fn issue_token(&self, spec: TokenSpec) -> Result<AdminOutcome, ServerError> {
        let principal_id = spec.principal_id.to_string();
        let principal = self.require_principal(&principal_id).await?;
        // Operations the holder could never use are refused, not issued. An
        // agent working for someone may manage that person's reminders.
        let works_for_someone = principal.kind == PrincipalKind::Agent
            && self.policy().acts_for(&principal_id).await?.is_some();
        let unusable: Vec<&str> = spec
            .operations
            .iter()
            .filter(|operation| match operation {
                Operation::ManageNotifications => {
                    principal.kind == PrincipalKind::Agent && !works_for_someone
                }
                Operation::Administer => !principal.admin || principal.kind == PrincipalKind::Agent,
                _ => false,
            })
            .map(|operation| operation.as_str())
            .collect();
        if !unusable.is_empty() {
            return Err(invalid(format!(
                "`{principal_id}` could never use {}: {}",
                unusable.join(", "),
                if principal.kind == PrincipalKind::Agent {
                    "agents cannot administer, and manage reminders only when they work for a user"
                } else {
                    "only admins can administer; make them admin first"
                }
            )));
        }
        let (spaces, all_spaces) = match spec.scope {
            TokenScope::AllSpaces => (BTreeSet::new(), true),
            TokenScope::Spaces(spaces) => {
                for space_id in &spaces {
                    self.require_configured_space(space_id)?;
                }
                (spaces, false)
            }
        };
        let secret = generate_token_secret()?;
        let token_id = match spec.token_id {
            Some(token_id) => token_id.to_string(),
            None => format!("{principal_id}-{}", &secret[4..12]),
        };
        if let Some(existing) = self.policy().get_token_metadata(&token_id).await?
            && !existing.is_revoked()
        {
            return Err(ServerError::Conflict(format!(
                "token `{token_id}` exists; revoke it first or pick another id"
            )));
        }
        let mut token =
            NewToken::from_raw_secret(&token_id, &secret, &principal_id, spaces, spec.operations)?
                .with_all_spaces(all_spaces);
        if let Some(description) = spec.description {
            token = token.with_description(description.as_str());
        }
        self.policy().issue_token(&token).await?;
        Ok(AdminOutcome {
            summary: format!("Issue token `{token_id}` for `{principal_id}`"),
            revision: None,
            issued_token: Some(IssuedToken { token_id, secret }),
        })
    }

    fn require_configured_space(&self, space_id: &SpaceId) -> Result<(), ServerError> {
        if self.runtime().settings.space(space_id.as_str()).is_some() {
            Ok(())
        } else {
            Err(invalid(format!("space `{space_id}` is not configured")))
        }
    }

    async fn require_principal(&self, principal_id: &str) -> Result<Principal, ServerError> {
        self.policy()
            .get_principal(principal_id)
            .await?
            .ok_or_else(|| invalid(format!("principal `{principal_id}` does not exist")))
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

    /// Refuses a change that would leave a space with members but no owner,
    /// when `principal_id` is its only owner.
    async fn ensure_another_owner(
        &self,
        space_id: &SpaceId,
        principal_id: &str,
    ) -> Result<(), ServerError> {
        let memberships = self.policy().list_memberships(Some(space_id)).await?;
        let is_owner = memberships.iter().any(|membership| {
            membership.principal_id == principal_id && membership.role == SpaceRole::owner()
        });
        let other_owner = memberships.iter().any(|membership| {
            membership.principal_id != principal_id && membership.role == SpaceRole::owner()
        });
        if is_owner && !other_owner {
            return Err(ServerError::Conflict(format!(
                "`{principal_id}` is the only owner of `{space_id}`; make someone else owner first"
            )));
        }
        Ok(())
    }
}

fn secret_changes(name: String, update: Option<SecretUpdate>) -> BTreeMap<String, SecretChange> {
    match update {
        Some(SecretUpdate::Set(value)) => {
            BTreeMap::from([(name, SecretChange::Set(value.expose().to_owned()))])
        }
        Some(SecretUpdate::Clear) => BTreeMap::from([(name, SecretChange::Remove)]),
        None => BTreeMap::new(),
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
    let (name, detail) = match action {
        AdminAction::PutSpace { space_id, .. } => ("put_space", space_id.to_string()),
        AdminAction::RemoveSpace { space_id } => ("remove_space", space_id.to_string()),
        AdminAction::PutPrincipal(spec) => ("put_principal", spec.principal_id.to_string()),
        AdminAction::RemovePrincipal { principal_id } => {
            ("remove_principal", principal_id.to_string())
        }
        AdminAction::SetMembership {
            space_id,
            principal_id,
            ..
        } => ("set_membership", format!("{space_id}/{principal_id}")),
        AdminAction::RemoveMembership {
            space_id,
            principal_id,
        } => ("remove_membership", format!("{space_id}/{principal_id}")),
        AdminAction::IssueToken(spec) => ("issue_token", spec.principal_id.to_string()),
        AdminAction::RevokeToken { token_id } => ("revoke_token", token_id.to_string()),
        AdminAction::PutModelProvider(spec) => ("put_model_provider", spec.name.to_string()),
        AdminAction::RemoveModelProvider { name } => ("remove_model_provider", name.to_string()),
        AdminAction::RouteTask(routing) => ("route_task", routing.task.to_string()),
        AdminAction::PutChannel(spec) => ("put_channel", spec.name.to_string()),
        AdminAction::RemoveChannel { name } => ("remove_channel", name.to_string()),
        AdminAction::SetReminderSchedule(_) => ("set_reminder_schedule", String::new()),
        AdminAction::SetIngestSettings { .. } => ("set_ingest_settings", String::new()),
        AdminAction::SetCommitter { .. } => ("set_committer", String::new()),
        AdminAction::MoveEntries(spec) => (
            "move_entries",
            format!("{}->{}:{}", spec.from, spec.to, spec.paths.len()),
        ),
        AdminAction::RenameSpace { space_id, new_id } => {
            ("rename_space", format!("{space_id}->{new_id}"))
        }
        AdminAction::PutEntryType(entry_type) => ("put_entry_type", entry_type.name.to_string()),
        AdminAction::RemoveEntryType { name } => ("remove_entry_type", name.to_string()),
        AdminAction::PutRole(spec) => ("put_role", spec.0.name.to_string()),
        AdminAction::RemoveRole { name } => ("remove_role", name.to_string()),
    };
    if detail.is_empty() {
        format!("admin:{name}")
    } else {
        format!("admin:{name}:{detail}")
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parse(value: serde_json::Value) -> Result<AdminAction, String> {
        serde_json::from_value(value).map_err(|error| error.to_string())
    }

    #[test]
    fn actions_that_cannot_make_sense_do_not_parse() {
        let refused = [
            json!({"action": "put_principal", "principal_id": "bot", "display_name": "Bot", "kind": "agent", "admin": true}),
            json!({"action": "put_principal", "principal_id": "Not Valid", "display_name": "X", "kind": "user"}),
            json!({"action": "issue_token", "principal_id": "anna", "operations": ["read"]}),
            json!({"action": "issue_token", "principal_id": "anna", "spaces": ["family"], "all_spaces": true, "operations": ["read"]}),
            json!({"action": "issue_token", "principal_id": "anna", "all_spaces": true, "operations": []}),
            json!({"action": "put_model_provider", "name": "offline", "adapter": "hashing"}),
            json!({"action": "put_model_provider", "name": "local", "adapter": "openai-compatible", "base_url": "http://x.org/v1", "options": {"server_fallbacks": false}}),
            json!({"action": "put_model_provider", "name": "local", "adapter": "openai-compatible"}),
            json!({"action": "put_model_provider", "name": "local", "adapter": "openai-compatible", "base_url": "http://x.org/v1", "timeout_seconds": 0}),
            json!({"action": "put_model_provider", "name": "x", "adapter": "no-such-adapter"}),
            json!({"action": "put_model_provider", "name": "local", "adapter": "openai-compatible", "base_url": "localhost:11434"}),
            json!({"action": "put_model_provider", "name": "a", "adapter": "anthropic", "api_key": {"set": "  "}}),
            json!({"action": "put_model_provider", "name": "a", "adapter": "anthropic", "max_retries": 99}),
            json!({"action": "put_channel", "name": "phone", "kind": "webhook"}),
            json!({"action": "put_channel", "name": "journal", "kind": "log", "url": "https://x.org"}),
            json!({"action": "set_reminder_schedule"}),
            json!({"action": "set_reminder_schedule", "tick_seconds": 0}),
            json!({"action": "set_ingest_settings", "settings": {"duplicate_similarity": 1.5}}),
            json!({"action": "set_ingest_settings", "settings": {"max_parts": 0}}),
            json!({"action": "set_committer", "name": "Memory", "email": "not an email"}),
            json!({"action": "route_task", "task": "extract", "routes": [{"provider": "a", "model": " ", "reasoning_effort": "medium"}]}),
            json!({"action": "route_task", "task": "extract", "routes": [{"provider": "a", "model": "m", "reasoning_effort": "huge"}]}),
            json!({"action": "route_task", "task": "embed", "routes": [{"provider": "a", "model": "m"}, {"provider": "b", "model": "m"}]}),
            json!({"action": "route_task", "task": "extract", "routes": [{"provider": "a", "model": "m"}, {"provider": "a", "model": "m"}]}),
            json!({"action": "route_task", "task": "extract", "route": {"provider": "a", "model": "m"}}),
            json!({"action": "put_space", "space_id": "family", "owner_names": [""]}),
            json!({"action": "remove_space", "space_id": "family", "extra": 1}),
            json!({"action": "put_entry_type", "name": "howto", "folder": "../etc", "description": "x"}),
            json!({"action": "put_entry_type", "name": "chore", "folder": "chores", "description": "x", "due_dates": "yes"}),
            json!({"action": "put_role", "name": "owner", "description": "x", "operations": ["read"]}),
            json!({"action": "put_role", "name": "helper", "description": "x", "operations": []}),
            json!({"action": "put_role", "name": "helper", "description": "x", "operations": ["administer"]}),
            json!({"action": "put_role", "name": "Helper", "description": "x", "operations": ["read"]}),
        ];
        for action in refused {
            assert!(parse(action.clone()).is_err(), "should not parse: {action}");
        }
    }

    #[test]
    fn valid_actions_parse_into_their_one_shape() {
        let chore = parse(json!({"action": "put_entry_type", "name": "chore", "folder": "chores", "description": "Housework", "due_dates": true})).unwrap();
        assert!(matches!(
            chore,
            AdminAction::PutEntryType(EntryType {
                due_dates: true,
                extractable: true,
                ..
            })
        ));
        let token = parse(json!({"action": "issue_token", "principal_id": "anna", "all_spaces": true, "operations": ["read"]})).unwrap();
        assert!(matches!(
            token,
            AdminAction::IssueToken(TokenSpec {
                scope: TokenScope::AllSpaces,
                ..
            })
        ));
        let provider = parse(json!({"action": "put_model_provider", "name": "local", "adapter": "openai-compatible", "base_url": "http://127.0.0.1:11434/v1"}))
            .unwrap();
        let AdminAction::PutModelProvider(spec) = provider else {
            panic!("provider");
        };
        assert_eq!(spec.adapter.as_str(), "openai-compatible");
        let with_option = parse(
            json!({"action": "put_model_provider", "name": "cloud", "adapter": "anthropic", "options": {"server_fallbacks": false}}),
        );
        assert!(
            with_option.is_ok(),
            "an adapter's declared option is accepted"
        );
        let channel = parse(json!({"action": "put_channel", "name": "phone", "kind": "webhook", "url": "https://hooks.example.org/x", "bearer_token": {"set": "t0k"}})).unwrap();
        let AdminAction::PutChannel(ChannelSpec {
            setup: ChannelSetup::Webhook { bearer_token, .. },
            ..
        }) = channel
        else {
            panic!("webhook");
        };
        assert!(
            !format!("{bearer_token:?}").contains("t0k"),
            "secrets never print"
        );
        let agent = parse(json!({"action": "put_principal", "principal_id": "bot", "display_name": "Bot", "kind": "agent"})).unwrap();
        assert!(matches!(
            agent,
            AdminAction::PutPrincipal(PrincipalSpec {
                role: PrincipalRole::Agent { acts_for: None },
                ..
            })
        ));
    }
}
