//! The admin API: one typed set of actions over the stored configuration
//! (entry types, models, reminder channels, ingest thresholds, git identity,
//! the owner's names). REST and MCP both call
//! [`MnemosyneService::administer`]; only the owner token gets through.
//!
//! Every action is parsed into a type that can only hold a valid shape: a
//! provider takes only the settings its adapter declares, a `log` channel no
//! URL. What depends on other state (the provider a route names) is checked
//! when the action runs.

use std::collections::BTreeMap;
use std::fmt;
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};

use mnemosyne_config::{Revision, SecretChange};
use mnemosyne_core::{
    ChannelName, EmailAddress, EntryType, EntryTypeName, HttpUrl, Line, ProviderName,
};
use mnemosyne_ingest::IngestSettings;
use mnemosyne_llm::{
    AdapterDescriptor, AdapterId, LlmTask, ProviderConfig, ReasoningEffort, Requirement, TaskRoute,
    adapter_descriptors, check_provider,
};
use mnemosyne_notify::{ChannelConfig, ChannelKind};
use serde::{Deserialize, Serialize};

use crate::api_types::DEFAULT_PAGE_SIZE;
use crate::error::ServerError;
use crate::paging::{Page, PageInfo, PageOffset, PageSize};
use crate::service::{MnemosyneService, OWNER};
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
// Actions

/// One change, as sent to `POST /v1/admin/actions` or the MCP `administer` tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum AdminAction {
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
    /// The names the owner goes by, so extraction knows who "I" is.
    SetOwnerNames {
        names: Vec<Line>,
    },
    /// The owner's own instructions for one use of the models; none clears
    /// them.
    SetInstructions {
        task: InstructionTask,
        #[serde(default)]
        text: Option<Instructions>,
    },
    /// Adds an entry type, or changes the one with that name.
    PutEntryType(EntryType),
    /// Removes an entry type (not the last one). Existing entries keep it,
    /// but new ones cannot use it and, without a type with due dates, they
    /// are no longer tracked or reminded.
    RemoveEntryType {
        name: EntryTypeName,
    },
}

/// What an action did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminOutcome {
    pub summary: String,
    /// The configuration revision written.
    #[serde(default)]
    pub revision: Option<i64>,
}

/// Names the admin UI offers in its forms.
#[derive(Debug, Clone, Serialize)]
pub struct AdminCatalog {
    pub tasks: Vec<LlmTask>,
    /// The provider adapters this build offers and what each takes.
    pub adapters: Vec<&'static AdapterDescriptor>,
    pub channel_kinds: Vec<ChannelKind>,
    pub reasoning_efforts: Vec<ReasoningEffort>,
    pub builtin_prompts: BuiltinPrompts,
    pub max_instruction_chars: usize,
}

/// What the owner's instructions are for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstructionTask {
    Assistant,
    Extraction,
}

/// Instructions to a model: not blank, at most [`Instructions::MAX_CHARS`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Instructions(String);

impl Instructions {
    pub const MAX_CHARS: usize = 8000;

    pub fn new(raw: &str) -> Result<Self, String> {
        let text = raw.trim();
        if text.is_empty() {
            return Err("instructions are not blank; leave `text` out to clear them".to_owned());
        }
        if text.chars().count() > Self::MAX_CHARS {
            return Err(format!(
                "instructions are at most {} characters",
                Self::MAX_CHARS
            ));
        }
        Ok(Self(text.to_owned()))
    }
}

impl TryFrom<String> for Instructions {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<Instructions> for String {
    fn from(instructions: Instructions) -> Self {
        instructions.0
    }
}

/// The built-in prompts the owner's instructions are added to, as they
/// read now.
#[derive(Debug, Clone, Serialize)]
pub struct BuiltinPrompts {
    pub assistant: String,
    pub extraction: String,
}

/// What a provider says it offers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderModels {
    pub provider: String,
    /// Model names as the provider gives them; a route may name others too.
    pub models: Vec<String>,
}

/// Everything the owner can change, in one read. Secrets appear only as the
/// names of those stored.
#[derive(Debug, Clone, Serialize)]
pub struct AdminOverview {
    pub revision: Revision,
    pub settings: ServiceSettings,
    pub stored_secrets: Vec<String>,
    /// Configuration the server could not put to use when it started.
    pub problems: Vec<String>,
    pub catalog: AdminCatalog,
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

fn invalid(message: impl Into<String>) -> ServerError {
    ServerError::BadRequest(message.into())
}

impl MnemosyneService {
    pub async fn admin_overview(
        &self,
        raw_token: Option<&str>,
    ) -> Result<AdminOverview, ServerError> {
        self.authenticate(raw_token)?;
        let runtime = self.runtime();
        let stored_secrets = self.config_store.secrets().await?.into_keys().collect();
        Ok(AdminOverview {
            revision: runtime.revision.clone(),
            settings: runtime.settings.clone(),
            stored_secrets,
            problems: runtime.problems.clone(),
            catalog: AdminCatalog {
                tasks: LlmTask::ALL.to_vec(),
                adapters: adapter_descriptors(),
                channel_kinds: vec![ChannelKind::Log, ChannelKind::Webhook],
                reasoning_efforts: vec![
                    ReasoningEffort::Low,
                    ReasoningEffort::Medium,
                    ReasoningEffort::High,
                    ReasoningEffort::Max,
                ],
                builtin_prompts: self.builtin_prompts(&runtime).await,
                max_instruction_chars: Instructions::MAX_CHARS,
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
        self.authenticate(raw_token)?;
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
        self.authenticate(raw_token)?;
        let page = Page::new(query.offset, query.limit, DEFAULT_PAGE_SIZE);
        let revisions = self.config_store.history(page.read_up_to()).await?;
        let (revisions, page) = page.cut(revisions);
        Ok(HistoryPage { revisions, page })
    }

    pub async fn administer(
        &self,
        raw_token: Option<&str>,
        action: AdminAction,
    ) -> Result<AdminOutcome, ServerError> {
        self.authenticate(raw_token)?;
        let actor_id = OWNER;
        match action {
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
                    .reconfigure(actor_id, &summary, secrets, |settings| {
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
                    .reconfigure(actor_id, &summary, secrets, |settings| {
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
                    .reconfigure(actor_id, &summary, BTreeMap::new(), |settings| {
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
                    .reconfigure(actor_id, &summary, secrets, |settings| {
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
                    .reconfigure(actor_id, &summary, secrets, |settings| {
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
                    .reconfigure(actor_id, &summary, BTreeMap::new(), |settings| {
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
                    .reconfigure(actor_id, &summary, BTreeMap::new(), |settings| {
                        settings.ingest = ingest;
                        Ok(())
                    })
                    .await?;
                Ok(config_outcome(summary, revision))
            }

            AdminAction::SetCommitter { name, email } => {
                let summary = format!("Commit to git as `{name} <{}>`", email.as_str());
                let revision = self
                    .reconfigure(actor_id, &summary, BTreeMap::new(), |settings| {
                        settings.committer_name = name;
                        settings.committer_email = email;
                        Ok(())
                    })
                    .await?;
                Ok(config_outcome(summary, revision))
            }

            AdminAction::SetOwnerNames { names } => {
                let names: Vec<String> = names.into_iter().map(String::from).collect();
                let summary = if names.is_empty() {
                    "Forget the owner's names".to_owned()
                } else {
                    format!("The owner goes by {}", names.join(", "))
                };
                let revision = self
                    .reconfigure(actor_id, &summary, BTreeMap::new(), |settings| {
                        settings.owner_names = names;
                        Ok(())
                    })
                    .await?;
                Ok(config_outcome(summary, revision))
            }

            AdminAction::SetInstructions { task, text } => {
                let text = text.map(String::from);
                let what = match task {
                    InstructionTask::Assistant => "the assistant",
                    InstructionTask::Extraction => "extraction",
                };
                let summary = match &text {
                    Some(_) => format!("Set the owner's instructions for {what}"),
                    None => format!("Clear the owner's instructions for {what}"),
                };
                let revision = self
                    .reconfigure(actor_id, &summary, BTreeMap::new(), |settings| {
                        match task {
                            InstructionTask::Assistant => settings.instructions.assistant = text,
                            InstructionTask::Extraction => settings.instructions.extraction = text,
                        }
                        Ok(())
                    })
                    .await?;
                Ok(config_outcome(summary, revision))
            }

            AdminAction::PutEntryType(entry_type) => {
                let summary = format!(
                    "Set entry type `{}` (folder `{}`)",
                    entry_type.name, entry_type.folder
                );
                let revision = self
                    .reconfigure(actor_id, &summary, BTreeMap::new(), |settings| {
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

            AdminAction::RemoveEntryType { name } => {
                let summary = format!("Remove entry type `{name}`");
                let revision = self
                    .reconfigure(actor_id, &summary, BTreeMap::new(), |settings| {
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
            json!({"action": "set_owner_names", "names": [""]}),
            json!({"action": "put_space", "space_id": "family"}),
            json!({"action": "issue_token", "principal_id": "anna", "all_spaces": true, "operations": ["read"]}),
            json!({"action": "route_task", "task": "chat", "routes": [{"provider": "a", "model": " ", "reasoning_effort": "medium"}]}),
            json!({"action": "route_task", "task": "chat", "routes": [{"provider": "a", "model": "m", "reasoning_effort": "huge"}]}),
            json!({"action": "route_task", "task": "embed", "routes": [{"provider": "a", "model": "m"}, {"provider": "b", "model": "m"}]}),
            json!({"action": "route_task", "task": "chat", "routes": [{"provider": "a", "model": "m"}, {"provider": "a", "model": "m"}]}),
            json!({"action": "route_task", "task": "chat", "route": {"provider": "a", "model": "m"}}),
            json!({"action": "put_entry_type", "name": "howto", "folder": "../etc", "description": "x"}),
            json!({"action": "put_entry_type", "name": "chore", "folder": "chores", "description": "x", "due_dates": "yes"}),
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
        for refused in [
            json!({"action": "set_instructions", "task": "assistant", "text": "  "}),
            json!({"action": "set_instructions", "task": "persona", "text": "Hi"}),
            json!({"action": "set_instructions", "task": "assistant", "text": "x".repeat(Instructions::MAX_CHARS + 1)}),
        ] {
            assert!(parse(refused).is_err());
        }
        assert!(matches!(
            parse(json!({"action": "set_instructions", "task": "extraction"})).unwrap(),
            AdminAction::SetInstructions {
                task: InstructionTask::Extraction,
                text: None
            }
        ));
        let names =
            parse(json!({"action": "set_owner_names", "names": ["Sam", "Samuel"]})).unwrap();
        assert!(matches!(names, AdminAction::SetOwnerNames { names } if names.len() == 2));
    }
}
