use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::adapter::{Adapter, AdapterDescriptor, adapter_descriptors, find_adapter};
use crate::error::LlmError;
use crate::model::LlmTask;

const DEFAULT_TIMEOUT_SECONDS: u64 = 120;
const DEFAULT_MAX_RETRIES: u32 = 2;

fn default_timeout_seconds() -> u64 {
    DEFAULT_TIMEOUT_SECONDS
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
/// [llm.tasks.extract]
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
    #[serde(default = "default_timeout_seconds")]
    pub timeout_seconds: u64,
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
            timeout_seconds: DEFAULT_TIMEOUT_SECONDS,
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

/// Which models serve each task. A chat task takes an ordered list: the
/// first model that answers wins, the rest are fallbacks. `embed` takes one
/// model, because vectors from different models cannot be compared. An empty
/// list or no `embed` leaves the task unavailable.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TaskRoutes {
    #[serde(
        default,
        deserialize_with = "one_or_many",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub extract: Vec<TaskRoute>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embed: Option<TaskRoute>,
    #[serde(
        default,
        deserialize_with = "one_or_many",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub summarize: Vec<TaskRoute>,
    #[serde(
        default,
        deserialize_with = "one_or_many",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub sensitive: Vec<TaskRoute>,
    #[serde(
        default,
        deserialize_with = "one_or_many",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub conflict_check: Vec<TaskRoute>,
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
    /// The routes of a chat task in order; `embed` gives its one route.
    pub fn routes(&self, task: LlmTask) -> &[TaskRoute] {
        match task {
            LlmTask::Extract => &self.extract,
            LlmTask::Embed => self.embed.as_slice(),
            LlmTask::Summarize => &self.summarize,
            LlmTask::Sensitive => &self.sensitive,
            LlmTask::ConflictCheck => &self.conflict_check,
        }
    }

    /// Routes `task` to `routes` in order; empty leaves it unrouted. For
    /// `embed`, more than one route is refused.
    pub fn set(&mut self, task: LlmTask, routes: Vec<TaskRoute>) -> Result<(), LlmError> {
        let slot = match task {
            LlmTask::Embed => {
                if routes.len() > 1 {
                    return Err(LlmError::Config(
                        "`embed` takes one model: vectors from different models cannot be compared"
                            .to_owned(),
                    ));
                }
                self.embed = routes.into_iter().next();
                return Ok(());
            }
            LlmTask::Extract => &mut self.extract,
            LlmTask::Summarize => &mut self.summarize,
            LlmTask::Sensitive => &mut self.sensitive,
            LlmTask::ConflictCheck => &mut self.conflict_check,
        };
        *slot = routes;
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
