use std::collections::BTreeMap;
use std::sync::Arc;

use crate::anthropic::AnthropicChatModel;
use crate::config::{LlmConfig, ProviderKind};
use crate::error::LlmError;
use crate::hashing::{DEFAULT_HASHING_DIMENSIONS, HashingEmbedder};
use crate::model::{ChatModel, EmbeddingModel, LlmTask};
use crate::openai_compatible::{OpenAiCompatibleChatModel, OpenAiCompatibleEmbedder};

const CHAT_TASKS: [LlmTask; 4] = [
    LlmTask::Extract,
    LlmTask::Summarize,
    LlmTask::Sensitive,
    LlmTask::ConflictCheck,
];

/// Resolves each task to the model configured for it.
#[derive(Default, Clone)]
pub struct ModelRouter {
    chat_models: BTreeMap<LlmTask, Arc<dyn ChatModel>>,
    embedder: Option<Arc<dyn EmbeddingModel>>,
}

impl ModelRouter {
    pub fn from_config(config: &LlmConfig) -> Result<Self, LlmError> {
        let mut router = Self::default();
        for task in CHAT_TASKS {
            let Some(route) = config.tasks.get(task) else {
                continue;
            };
            let provider = config.providers.get(&route.provider).ok_or_else(|| {
                LlmError::Config(format!(
                    "task `{task}` uses unknown provider `{}`",
                    route.provider
                ))
            })?;
            let model: Arc<dyn ChatModel> = match provider.kind {
                ProviderKind::Anthropic => {
                    Arc::new(AnthropicChatModel::new(&route.provider, provider, route)?)
                }
                ProviderKind::OpenaiCompatible => Arc::new(OpenAiCompatibleChatModel::new(
                    &route.provider,
                    provider,
                    route,
                )?),
                ProviderKind::Hashing => {
                    return Err(LlmError::Config(format!(
                        "task `{task}` needs a chat model, but provider `{}` only embeds",
                        route.provider
                    )));
                }
            };
            router.chat_models.insert(task, model);
        }

        if let Some(route) = &config.tasks.embed {
            let provider = config.providers.get(&route.provider).ok_or_else(|| {
                LlmError::Config(format!(
                    "task `embed` uses unknown provider `{}`",
                    route.provider
                ))
            })?;
            let embedder: Arc<dyn EmbeddingModel> = match provider.kind {
                ProviderKind::OpenaiCompatible => Arc::new(OpenAiCompatibleEmbedder::new(
                    &route.provider,
                    provider,
                    route,
                )?),
                ProviderKind::Hashing => Arc::new(HashingEmbedder::new(
                    route.dimensions.unwrap_or(DEFAULT_HASHING_DIMENSIONS),
                )),
                ProviderKind::Anthropic => {
                    return Err(LlmError::Config(format!(
                        "provider `{}` (anthropic) cannot serve embeddings",
                        route.provider
                    )));
                }
            };
            router.embedder = Some(embedder);
        }
        Ok(router)
    }

    pub fn with_chat_model(mut self, task: LlmTask, model: Arc<dyn ChatModel>) -> Self {
        self.chat_models.insert(task, model);
        self
    }

    pub fn with_embedder(mut self, embedder: Arc<dyn EmbeddingModel>) -> Self {
        self.embedder = Some(embedder);
        self
    }

    /// The chat model for `task`. Conflict checks and summaries fall back to
    /// the extraction model; `sensitive` never falls back, so sensitive text
    /// cannot leak to a model that was not chosen for it.
    pub fn chat_model(&self, task: LlmTask) -> Result<Arc<dyn ChatModel>, LlmError> {
        let fallback = match task {
            LlmTask::ConflictCheck | LlmTask::Summarize => Some(LlmTask::Extract),
            LlmTask::Extract | LlmTask::Sensitive | LlmTask::Embed => None,
        };
        self.chat_models
            .get(&task)
            .or_else(|| fallback.and_then(|fallback_task| self.chat_models.get(&fallback_task)))
            .cloned()
            .ok_or(LlmError::Unrouted(task))
    }

    pub fn embedder(&self) -> Option<Arc<dyn EmbeddingModel>> {
        self.embedder.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ProviderConfig, TaskRoute};
    use crate::scripted::ScriptedChatModel;

    #[test]
    fn sensitive_never_falls_back_but_conflict_check_does() {
        let router = ModelRouter::default().with_chat_model(
            LlmTask::Extract,
            Arc::new(ScriptedChatModel::new("cloud", [])),
        );
        assert_eq!(
            router
                .chat_model(LlmTask::ConflictCheck)
                .unwrap()
                .describe(),
            "cloud"
        );
        assert!(matches!(
            router.chat_model(LlmTask::Sensitive),
            Err(LlmError::Unrouted(LlmTask::Sensitive))
        ));
    }

    #[test]
    fn rejects_mismatched_provider_capabilities() {
        let mut config = LlmConfig::default();
        config.providers.insert(
            "local-hash".to_owned(),
            ProviderConfig::new(ProviderKind::Hashing),
        );
        config.tasks.extract = Some(TaskRoute::new("local-hash", "none"));
        assert!(matches!(
            ModelRouter::from_config(&config),
            Err(LlmError::Config(_))
        ));

        config.tasks.extract = None;
        config.tasks.embed = Some(TaskRoute::new("missing", "none"));
        assert!(matches!(
            ModelRouter::from_config(&config),
            Err(LlmError::Config(_))
        ));

        config.tasks.embed = Some(TaskRoute::new("local-hash", "fnv"));
        let router = ModelRouter::from_config(&config).unwrap();
        assert_eq!(router.embedder().unwrap().describe(), "hashing/256");
    }
}
