//! The bot's own model: providers (with sealed API keys) and the models
//! that answer, in fallback order, checked as the service checks its own.
//! Without any, the service's assistant answers instead.

use std::collections::BTreeMap;
use std::sync::Arc;

use mnemosyne_llm::{
    AdapterDescriptor, AdapterId, ChatModel, LlmConfig, LlmTask, ModelRouter, ModelTarget,
    ProviderConfig, Requirement, adapter_descriptors, check_provider, check_route,
};
use serde::{Deserialize, Serialize};

use crate::state::{BotState, StateError, StoredProvider};

const DEFAULT_TIMEOUT_SECONDS: u64 = 120;
const MAX_PROVIDER_NAME: usize = 32;

/// A change to the API key.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum ApiKeyChange {
    Set { set: String },
    Clear(ClearWord),
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClearWord {
    Clear,
}

/// What `PUT /api/v1/model/providers/{name}` takes.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderRequest {
    pub adapter: String,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub allow_sensitive: bool,
    /// Absent keeps the stored key.
    #[serde(default)]
    pub api_key: Option<ApiKeyChange>,
    /// Absent: the default; `null`: as long as the model needs.
    #[serde(default, deserialize_with = "present")]
    pub timeout_seconds: Option<Option<u64>>,
    #[serde(default)]
    pub options: BTreeMap<String, bool>,
}

/// Tells a field set to `null` from one left out.
fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderView {
    pub name: String,
    pub adapter: String,
    pub base_url: Option<String>,
    pub allow_sensitive: bool,
    pub has_api_key: bool,
    pub timeout_seconds: Option<u64>,
    pub options: BTreeMap<String, bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelView {
    pub adapters: Vec<&'static AdapterDescriptor>,
    pub providers: Vec<ProviderView>,
    pub routes: Vec<ModelTarget>,
    /// `own` when the bot's models answer, `server` when the service's
    /// assistant does.
    pub uses: &'static str,
}

#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("{0}")]
    Invalid(String),

    #[error("{0}")]
    InUse(String),

    #[error("{0}")]
    Unknown(String),

    #[error("{0}")]
    State(#[from] StateError),
}

pub fn view(state: &BotState) -> ModelView {
    let routes = state.model_routes();
    ModelView {
        adapters: adapter_descriptors()
            .into_iter()
            .filter(|descriptor| descriptor.serves_chat)
            .collect(),
        providers: state
            .model_providers()
            .into_iter()
            .map(|(name, provider)| ProviderView {
                name,
                adapter: provider.adapter,
                base_url: provider.base_url,
                allow_sensitive: provider.allow_sensitive,
                has_api_key: provider.api_key.is_some(),
                timeout_seconds: provider.timeout_seconds,
                options: provider.options,
            })
            .collect(),
        uses: if routes.is_empty() { "server" } else { "own" },
        routes,
    }
}

/// Adds or changes a provider.
pub fn put_provider(
    state: &BotState,
    name: &str,
    request: ProviderRequest,
) -> Result<(), ModelError> {
    let well_formed = !name.is_empty()
        && name.len() <= MAX_PROVIDER_NAME
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    if !well_formed {
        return Err(ModelError::Invalid(
            "a provider name is 1 to 32 lowercase letters, digits and `-`".to_owned(),
        ));
    }
    let adapter =
        AdapterId::new(&request.adapter).map_err(|error| ModelError::Invalid(error.to_string()))?;
    let descriptor = adapter.descriptor();
    if !descriptor.serves_chat {
        return Err(ModelError::Invalid(format!(
            "{} cannot hold conversations",
            descriptor.label
        )));
    }
    let base_url = request
        .base_url
        .map(|url| url.trim().to_owned())
        .filter(|url| !url.is_empty());
    if let Some(url) = &base_url
        && !(url.starts_with("http://") || url.starts_with("https://"))
    {
        return Err(ModelError::Invalid(
            "the base URL starts with http:// or https://".to_owned(),
        ));
    }
    let mut providers = state.model_providers();
    let stored_key = providers
        .get(name)
        .filter(|provider| provider.adapter == request.adapter)
        .and_then(|provider| provider.api_key.clone());
    let api_key = match request.api_key {
        None => stored_key,
        Some(ApiKeyChange::Clear(_)) => None,
        Some(ApiKeyChange::Set { set }) => {
            let key = set.trim();
            if key.is_empty() {
                return Err(ModelError::Invalid("the API key is empty".to_owned()));
            }
            Some(state.seal(key))
        }
    };
    check_provider(
        descriptor,
        base_url.as_deref(),
        api_key.is_some(),
        &request.options,
    )
    .map_err(ModelError::Invalid)?;
    if descriptor.api_key == Requirement::Required && api_key.is_none() {
        return Err(ModelError::Invalid(format!(
            "{} needs an API key",
            descriptor.label
        )));
    }
    let timeout_seconds = request
        .timeout_seconds
        .unwrap_or(Some(DEFAULT_TIMEOUT_SECONDS));
    if timeout_seconds == Some(0) {
        return Err(ModelError::Invalid(
            "`timeout_seconds` is at least 1; `null` waits as long as needed".to_owned(),
        ));
    }
    providers.insert(
        name.to_owned(),
        StoredProvider {
            adapter: request.adapter,
            base_url,
            allow_sensitive: request.allow_sensitive,
            api_key,
            timeout_seconds,
            options: request.options,
        },
    );
    let routes = state.model_routes();
    // A provider that changed adapter may no longer suit its routes.
    build(state, &providers, &routes)?;
    state.set_model(providers, routes)?;
    Ok(())
}

pub fn remove_provider(state: &BotState, name: &str) -> Result<(), ModelError> {
    let mut providers = state.model_providers();
    if providers.remove(name).is_none() {
        return Err(ModelError::Unknown(format!("no provider `{name}`")));
    }
    let routes = state.model_routes();
    if routes.iter().any(|route| route.provider == name) {
        return Err(ModelError::InUse(format!(
            "a model in the list uses `{name}`; take it out first"
        )));
    }
    state.set_model(providers, routes)?;
    Ok(())
}

pub fn set_routes(state: &BotState, routes: Vec<ModelTarget>) -> Result<(), ModelError> {
    let providers = state.model_providers();
    build(state, &providers, &routes)?;
    state.set_model(providers, routes)?;
    Ok(())
}

/// The provider's configuration with its key opened.
pub fn provider_config(
    state: &BotState,
    provider: &StoredProvider,
) -> Result<ProviderConfig, ModelError> {
    let adapter = AdapterId::new(&provider.adapter)
        .map_err(|error| ModelError::Invalid(error.to_string()))?;
    let mut config = ProviderConfig::new(adapter);
    config.base_url = provider.base_url.clone();
    config.allow_sensitive = provider.allow_sensitive;
    config.api_key = provider
        .api_key
        .as_deref()
        .map(|sealed| state.open_sealed(sealed))
        .transpose()?;
    config.timeout_seconds = provider.timeout_seconds;
    config.options = provider.options.clone();
    Ok(config)
}

/// Checks the settings and builds the model that answers: `None` without
/// routes.
pub fn build(
    state: &BotState,
    providers: &BTreeMap<String, StoredProvider>,
    routes: &[ModelTarget],
) -> Result<Option<Arc<dyn ChatModel>>, ModelError> {
    if routes.is_empty() {
        return Ok(None);
    }
    let mut config = LlmConfig::default();
    for (name, provider) in providers {
        config
            .providers
            .insert(name.clone(), provider_config(state, provider)?);
    }
    for route in routes {
        if route.model.trim().is_empty() {
            return Err(ModelError::Invalid("a model needs a name".to_owned()));
        }
        let provider = config
            .providers
            .get(&route.provider)
            .ok_or_else(|| ModelError::Invalid(format!("no provider `{}`", route.provider)))?;
        check_route(LlmTask::Agent, route, provider).map_err(ModelError::Invalid)?;
    }
    config.tasks.agent = routes.to_vec();
    let router = ModelRouter::from_config(&config)
        .map_err(|error| ModelError::Invalid(error.to_string()))?;
    let model = router
        .chat_for(LlmTask::Agent, false)
        .map_err(|error| ModelError::Invalid(error.to_string()))?;
    Ok(Some(Arc::new(model)))
}

/// The model the stored settings give.
pub fn current(state: &BotState) -> Result<Option<Arc<dyn ChatModel>>, ModelError> {
    build(state, &state.model_providers(), &state.model_routes())
}
