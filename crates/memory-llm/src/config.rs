use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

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

fn default_true() -> bool {
    true
}

/// `[llm]` section of the server configuration.
///
/// ```toml
/// [llm.providers.anthropic]
/// kind = "anthropic"
/// api_key_file = "/run/secrets/anthropic"
///
/// [llm.providers.local]
/// kind = "openai-compatible"
/// base_url = "http://127.0.0.1:11434/v1"
///
/// [llm.tasks.extract]
/// provider = "anthropic"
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    /// Claude Messages API.
    Anthropic,
    /// `/chat/completions` and `/embeddings` (OpenAI, Ollama, vLLM, llama.cpp).
    OpenaiCompatible,
    /// Local deterministic feature-hashing embedder; no network, no model.
    Hashing,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub kind: ProviderKind,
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
    /// Anthropic only: ask the API to re-run a declined request on its
    /// recommended fallback model (`fallbacks: "default"`). Turn off for
    /// models without server-side fallback, such as Haiku.
    #[serde(default = "default_true")]
    pub server_fallbacks: bool,
}

impl ProviderConfig {
    pub fn new(kind: ProviderKind) -> Self {
        Self {
            kind,
            base_url: None,
            api_key_env: None,
            api_key_file: None,
            api_key: None,
            timeout_seconds: DEFAULT_TIMEOUT_SECONDS,
            max_retries: DEFAULT_MAX_RETRIES,
            server_fallbacks: true,
        }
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

/// Which provider and model serve each task. Unrouted tasks are unavailable.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TaskRoutes {
    #[serde(default)]
    pub extract: Option<TaskRoute>,
    #[serde(default)]
    pub embed: Option<TaskRoute>,
    #[serde(default)]
    pub summarize: Option<TaskRoute>,
    #[serde(default)]
    pub sensitive: Option<TaskRoute>,
    #[serde(default)]
    pub conflict_check: Option<TaskRoute>,
}

impl TaskRoutes {
    pub fn get(&self, task: LlmTask) -> Option<&TaskRoute> {
        match task {
            LlmTask::Extract => self.extract.as_ref(),
            LlmTask::Embed => self.embed.as_ref(),
            LlmTask::Summarize => self.summarize.as_ref(),
            LlmTask::Sensitive => self.sensitive.as_ref(),
            LlmTask::ConflictCheck => self.conflict_check.as_ref(),
        }
    }

    /// Routes `task` to `route`, or leaves it unrouted with `None`.
    pub fn set(&mut self, task: LlmTask, route: Option<TaskRoute>) {
        let slot = match task {
            LlmTask::Extract => &mut self.extract,
            LlmTask::Embed => &mut self.embed,
            LlmTask::Summarize => &mut self.summarize,
            LlmTask::Sensitive => &mut self.sensitive,
            LlmTask::ConflictCheck => &mut self.conflict_check,
        };
        *slot = route;
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskRoute {
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    /// Anthropic `output_config.effort` (`low` … `max`).
    #[serde(default)]
    pub effort: Option<String>,
    /// Vector size for the `hashing` embedder.
    #[serde(default)]
    pub dimensions: Option<usize>,
}

impl TaskRoute {
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            model: model.into(),
            max_tokens: None,
            effort: None,
            dimensions: None,
        }
    }
}
