use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::adapter::{Adapter, AdapterDescriptor, adapter_descriptors, find_adapter};
use crate::error::LlmError;
use crate::model::LlmTask;

const DEFAULT_TIMEOUT_SECONDS: u64 = 120;
const DEFAULT_MAX_RETRIES: u32 = 2;

fn default_timeout_seconds() -> Option<u64> {
    Some(DEFAULT_TIMEOUT_SECONDS)
}

fn default_max_retries() -> u32 {
    DEFAULT_MAX_RETRIES
}

/// `[llm]` section of the server configuration.
///
/// ```toml
/// [llm.providers.cloud]
/// adapter = "anthropic"
/// api_key_file = "/run/secrets/cloud-key"
///
/// [llm.providers.local]
/// adapter = "openai-compatible"
/// base_url = "http://127.0.0.1:11434/v1"
///
/// [llm.tasks.chat]
/// provider = "cloud"
/// model = "claude-opus-5-5"
///
/// [llm.tasks.embed]
/// provider = "local"
/// model = "nomic-embed-text"
/// ```
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LlmConfig {
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderConfig>,
    #[serde(default)]
    pub tasks: TaskRoutes,
}

/// The adapter that talks to a provider, by id (see [`crate::ADAPTERS`]).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AdapterId(String);

impl AdapterId {
    pub fn new(id: &str) -> Result<Self, LlmError> {
        if find_adapter(id).is_some() {
            Ok(Self(id.to_owned()))
        } else {
            let known: Vec<&str> = adapter_descriptors()
                .iter()
                .map(|descriptor| descriptor.id)
                .collect();
            Err(LlmError::Config(format!(
                "unknown adapter `{id}`; this build offers: {}",
                known.join(", ")
            )))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn adapter(&self) -> &'static dyn Adapter {
        find_adapter(&self.0).expect("checked when made")
    }

    pub fn descriptor(&self) -> &'static AdapterDescriptor {
        self.adapter().descriptor()
    }
}

impl TryFrom<String> for AdapterId {
    type Error = LlmError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<AdapterId> for String {
    fn from(id: AdapterId) -> Self {
        id.0
    }
}

impl std::fmt::Display for AdapterId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderConfig {
    #[serde(alias = "kind")]
    pub adapter: AdapterId,
    #[serde(default)]
    pub base_url: Option<String>,
    /// Name of an environment variable holding the API key.
    #[serde(default)]
    pub api_key_env: Option<String>,
    /// File holding the API key (sops-nix / agenix secrets).
    #[serde(default)]
    pub api_key_file: Option<PathBuf>,
    /// API key from the secret store; set at runtime, never serialized.
    #[serde(skip)]
    pub api_key: Option<String>,
    /// How long to wait for an answer; `None` waits as long as the model
    /// needs (slow hardware). Connecting always gives up after
    /// [`crate::CONNECT_TIMEOUT_SECONDS`].
    #[serde(default = "default_timeout_seconds")]
    pub timeout_seconds: Option<u64>,
    /// Retries for timeouts, connection errors, HTTP 408/429 and 5xx.
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    /// Settings particular to the adapter, as it declares them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, bool>,
}

impl ProviderConfig {
    pub fn new(adapter: AdapterId) -> Self {
        Self {
            adapter,
            base_url: None,
            api_key_env: None,
            api_key_file: None,
            api_key: None,
            timeout_seconds: Some(DEFAULT_TIMEOUT_SECONDS),
            max_retries: DEFAULT_MAX_RETRIES,
            options: BTreeMap::new(),
        }
    }

    /// An adapter option, or its declared default.
    pub fn option(&self, key: &str) -> bool {
        self.options.get(key).copied().unwrap_or_else(|| {
            self.adapter
                .descriptor()
                .options
                .iter()
                .find(|option| option.key == key)
                .is_some_and(|option| option.default)
        })
    }

    /// Reads the API key from the configured source, if any.
    pub fn resolve_api_key(&self, provider_name: &str) -> Result<Option<String>, LlmError> {
        if let Some(api_key) = &self.api_key {
            return Ok(Some(api_key.clone()));
        }
        match (&self.api_key_env, &self.api_key_file) {
            (Some(_), Some(_)) => Err(LlmError::Config(format!(
                "provider `{provider_name}` sets both `api_key_env` and `api_key_file`"
            ))),
            (Some(variable), None) => std::env::var(variable).map(Some).map_err(|_| {
                LlmError::Config(format!(
                    "provider `{provider_name}`: environment variable `{variable}` is not set"
                ))
            }),
            (None, Some(path)) => fs::read_to_string(path)
                .map(|secret| Some(secret.trim().to_owned()))
                .map_err(|error| {
                    LlmError::Config(format!(
                        "provider `{provider_name}`: cannot read `{}`: {error}",
                        path.display()
                    ))
                }),
            (None, None) => Ok(None),
        }
    }
}

/// Which models serve each route. A chat route takes an ordered list: the
/// first model that answers wins, the rest are fallbacks. An embedding route
/// takes one model, because vectors from different models cannot be
/// compared. An empty list or no model leaves the route unavailable.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "StoredTaskRoutes")]
pub struct TaskRoutes {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub chat: Vec<TaskRoute>,
    /// Local/self-hosted chat models for sensitive data; never falls back to `chat`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sensitive_chat: Vec<TaskRoute>,
    /// Conversations with tools; empty means they use `chat`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub agent: Vec<TaskRoute>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embed: Option<TaskRoute>,
    /// Speech to text, in fallback order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub transcribe: Vec<TaskRoute>,
}

/// Routes as stored, including earlier task names: `extract` became `chat`
/// (or `conflict_check`, when only that was set); `summarize` was never used.
/// The private routes (`private_chat`, earlier `sensitive`, and
/// `private_embed`) served private spaces. When set they win, so text that
/// reached only the models chosen for private data still does.
#[derive(Deserialize)]
struct StoredTaskRoutes {
    #[serde(default, deserialize_with = "one_or_many")]
    chat: Vec<TaskRoute>,
    #[serde(default, deserialize_with = "one_or_many")]
    sensitive_chat: Vec<TaskRoute>,
    #[serde(default, deserialize_with = "one_or_many")]
    private_chat: Vec<TaskRoute>,
    #[serde(default)]
    agent: Vec<TaskRoute>,
    #[serde(default)]
    embed: Option<TaskRoute>,
    #[serde(default)]
    private_embed: Option<TaskRoute>,
    #[serde(default)]
    transcribe: Vec<TaskRoute>,
    #[serde(default, deserialize_with = "one_or_many")]
    extract: Vec<TaskRoute>,
    #[serde(default, deserialize_with = "one_or_many")]
    conflict_check: Vec<TaskRoute>,
    #[serde(default, deserialize_with = "one_or_many")]
    sensitive: Vec<TaskRoute>,
    #[serde(default, rename = "summarize", deserialize_with = "one_or_many")]
    _summarize: Vec<TaskRoute>,
}

impl From<StoredTaskRoutes> for TaskRoutes {
    fn from(stored: StoredTaskRoutes) -> Self {
        let first_set = |lists: [Vec<TaskRoute>; 3]| {
            lists
                .into_iter()
                .find(|list| !list.is_empty())
                .unwrap_or_default()
        };
        let ordinary_chat = first_set([stored.chat, stored.extract, stored.conflict_check]);
        Self {
            chat: first_set([stored.private_chat, stored.sensitive, ordinary_chat]),
            sensitive_chat: stored.sensitive_chat,
            agent: stored.agent,
            embed: stored.private_embed.or(stored.embed),
            transcribe: stored.transcribe,
        }
    }
}

/// Reads a route list, or one route as written before lists (or `null`).
fn one_or_many<'de, D>(deserializer: D) -> Result<Vec<TaskRoute>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        Many(Vec<TaskRoute>),
        One(TaskRoute),
    }
    Ok(match Option::<OneOrMany>::deserialize(deserializer)? {
        None => Vec::new(),
        Some(OneOrMany::One(route)) => vec![route],
        Some(OneOrMany::Many(routes)) => routes,
    })
}

impl TaskRoutes {
    /// The routes of a chat route in order; an embedding route gives its one model.
    pub fn routes(&self, task: LlmTask) -> &[TaskRoute] {
        match task {
            LlmTask::Chat => &self.chat,
            LlmTask::SensitiveChat => &self.sensitive_chat,
            LlmTask::Agent => &self.agent,
            LlmTask::Embed => self.embed.as_slice(),
            LlmTask::Transcribe => &self.transcribe,
        }
    }

    /// Routes `task` to `routes` in order; empty leaves it unrouted. An
    /// embedding route refuses more than one model.
    pub fn set(&mut self, task: LlmTask, routes: Vec<TaskRoute>) -> Result<(), LlmError> {
        match task {
            LlmTask::Embed => {
                if routes.len() > 1 {
                    return Err(LlmError::Config(format!(
                        "`{task}` takes one model: vectors from different models cannot be compared"
                    )));
                }
                self.embed = routes.into_iter().next();
            }
            LlmTask::Chat => self.chat = routes,
            LlmTask::SensitiveChat => self.sensitive_chat = routes,
            LlmTask::Agent => self.agent = routes,
            LlmTask::Transcribe => self.transcribe = routes,
        }
        Ok(())
    }

    /// Whether any task routes to `provider`.
    pub fn uses_provider(&self, provider: &str) -> bool {
        LlmTask::ALL.iter().any(|task| {
            self.routes(*task)
                .iter()
                .any(|route| route.provider == provider)
        })
    }
}

/// How much reasoning a chat model may spend; adapters map it to their
/// provider's own setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    Low,
    Medium,
    High,
    Max,
}

impl ReasoningEffort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Max => "max",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskRoute {
    pub provider: String,
    pub model: String,
    /// Longest answer, for chat tasks.
    #[serde(default, alias = "max_tokens", skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    /// For chat tasks, where the adapter supports it.
    #[serde(default, alias = "effort", skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Vector size, for embeddings, where the adapter supports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<usize>,
}

impl TaskRoute {
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            model: model.into(),
            max_output_tokens: None,
            reasoning_effort: None,
            dimensions: None,
        }
    }
}
