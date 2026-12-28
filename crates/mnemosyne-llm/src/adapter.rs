//! Model providers behind one interface. The rest of the service only knows
//! generic concepts (chat, embeddings, output length, reasoning effort,
//! vector size); each adapter maps them to one provider's wire format and
//! describes itself, so the server, its configuration checks and the admin UI
//! never name a vendor. Adding or replacing a provider means one module that
//! implements [`Adapter`] and an entry in [`ADAPTERS`].

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::Serialize;

use crate::anthropic::AnthropicAdapter;
use crate::config::{ProviderConfig, TaskRoute};
use crate::error::LlmError;
use crate::model::{ChatModel, EmbeddingModel, LlmFuture, LlmTask, TranscriptionModel};
use crate::openai_compatible::OpenAiCompatibleAdapter;

/// Whether an adapter takes a setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Requirement {
    Unused,
    Optional,
    Required,
}

/// A yes/no setting particular to one adapter.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct AdapterOption {
    pub key: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub default: bool,
}

/// What an adapter can do and which settings it takes.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct AdapterDescriptor {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub serves_chat: bool,
    pub serves_embeddings: bool,
    /// Speech to text.
    pub serves_transcription: bool,
    pub base_url: Requirement,
    pub default_base_url: Option<&'static str>,
    pub api_key: Requirement,
    /// Talks over the network, so timeouts and retries apply.
    pub networked: bool,
    /// Can point to a local or self-hosted endpoint (eligible for `sensitive_chat`).
    pub self_hosted_capable: bool,
    /// Generic route options it understands.
    pub max_output_tokens: bool,
    pub reasoning_effort: bool,
    pub dimensions: bool,
    pub options: &'static [AdapterOption],
}

/// One kind of model provider.
pub trait Adapter: Send + Sync {
    fn descriptor(&self) -> &'static AdapterDescriptor;

    fn chat_model(
        &self,
        provider_name: &str,
        _provider: &ProviderConfig,
        _route: &TaskRoute,
    ) -> Result<Arc<dyn ChatModel>, LlmError> {
        Err(LlmError::Config(format!(
            "provider `{provider_name}` ({}) cannot serve chat tasks",
            self.descriptor().label
        )))
    }

    fn embedding_model(
        &self,
        provider_name: &str,
        _provider: &ProviderConfig,
        _route: &TaskRoute,
    ) -> Result<Arc<dyn EmbeddingModel>, LlmError> {
        Err(LlmError::Config(format!(
            "provider `{provider_name}` ({}) cannot serve embeddings",
            self.descriptor().label
        )))
    }

    fn transcription_model(
        &self,
        provider_name: &str,
        _provider: &ProviderConfig,
        _route: &TaskRoute,
    ) -> Result<Arc<dyn TranscriptionModel>, LlmError> {
        Err(LlmError::Config(format!(
            "provider `{provider_name}` ({}) cannot transcribe speech",
            self.descriptor().label
        )))
    }

    /// The models the provider offers, as it names them, for pickers. Any
    /// other name is still accepted in a route.
    fn list_models<'a>(
        &'a self,
        provider_name: &'a str,
        provider: &'a ProviderConfig,
    ) -> LlmFuture<'a, Vec<String>>;
}

/// Every adapter this build offers.
pub const ADAPTERS: [&dyn Adapter; 2] = [&OpenAiCompatibleAdapter, &AnthropicAdapter];

pub fn find_adapter(id: &str) -> Option<&'static dyn Adapter> {
    ADAPTERS
        .into_iter()
        .find(|adapter| adapter.descriptor().id == id)
}

pub fn adapter_descriptors() -> Vec<&'static AdapterDescriptor> {
    ADAPTERS
        .into_iter()
        .map(|adapter| adapter.descriptor())
        .collect()
}

/// Checks provider settings against what its adapter takes.
pub fn check_provider(
    descriptor: &AdapterDescriptor,
    base_url: Option<&str>,
    has_api_key: bool,
    options: &BTreeMap<String, bool>,
) -> Result<(), String> {
    match (descriptor.base_url, base_url.is_some()) {
        (Requirement::Unused, true) => {
            return Err(format!("{} takes no base URL", descriptor.label));
        }
        (Requirement::Required, false) => {
            return Err(format!("{} needs a base URL", descriptor.label));
        }
        _ => {}
    }
    if descriptor.api_key == Requirement::Unused && has_api_key {
        return Err(format!("{} takes no API key", descriptor.label));
    }
    if let Some(unknown) = options.keys().find(|key| {
        !descriptor
            .options
            .iter()
            .any(|option| option.key == key.as_str())
    }) {
        return Err(format!("{} has no option `{unknown}`", descriptor.label));
    }
    Ok(())
}

/// Checks that a route's provider can serve `task` with the options given.
pub fn check_route(
    task: LlmTask,
    route: &TaskRoute,
    provider: &ProviderConfig,
) -> Result<(), String> {
    let descriptor = provider.adapter.descriptor();
    let is_embed = task.is_embed();
    let (served, what) = match task {
        LlmTask::Embed => (descriptor.serves_embeddings, "serve embeddings"),
        LlmTask::Transcribe => (descriptor.serves_transcription, "transcribe speech"),
        LlmTask::Chat | LlmTask::SensitiveChat | LlmTask::Agent => {
            (descriptor.serves_chat, "serve chat tasks")
        }
    };
    if !served {
        return Err(format!(
            "task `{task}`: provider `{}` ({}) cannot {what}",
            route.provider, descriptor.label
        ));
    }
    if task == LlmTask::SensitiveChat && !descriptor.self_hosted_capable {
        return Err(format!(
            "task `{task}`: provider `{}` ({}) is a cloud API and cannot serve sensitive data",
            route.provider, descriptor.label
        ));
    }
    let unsupported = |option: &str| {
        Err(format!(
            "task `{task}`: provider `{}` ({}) does not support `{option}`",
            route.provider, descriptor.label
        ))
    };
    if route.max_output_tokens.is_some() && (!task.is_chat() || !descriptor.max_output_tokens) {
        return unsupported("max_output_tokens");
    }
    if route.reasoning_effort.is_some() && (!task.is_chat() || !descriptor.reasoning_effort) {
        return unsupported("reasoning_effort");
    }
    if route.dimensions.is_some() && (!is_embed || !descriptor.dimensions) {
        return unsupported("dimensions");
    }
    Ok(())
}
