use std::collections::BTreeMap;
use std::sync::Arc;

use crate::config::LlmConfig;
use crate::error::LlmError;
use crate::model::{ChatModel, ChatRequest, ChatResponse, EmbeddingModel, LlmFuture, LlmTask};

const CHAT_TASKS: [LlmTask; 4] = [
    LlmTask::Extract,
    LlmTask::Summarize,
    LlmTask::Sensitive,
    LlmTask::ConflictCheck,
];

/// A task's models in order: each failure (an outage, an error status, a
/// refusal, an answer cut short or malformed) passes the request to the next
/// model, and the last failure is returned when none answers.
struct FallbackChain {
    task: LlmTask,
    models: Vec<Arc<dyn ChatModel>>,
}

impl ChatModel for FallbackChain {
    fn describe(&self) -> String {
        self.models
            .iter()
            .map(|model| model.describe())
            .collect::<Vec<_>>()
            .join(", then ")
    }

    fn complete<'a>(&'a self, request: &'a ChatRequest) -> LlmFuture<'a, ChatResponse> {
        Box::pin(async move {
            let mut failure = None;
            for (index, model) in self.models.iter().enumerate() {
                match model.complete(request).await {
                    Ok(response) => return Ok(response),
                    Err(error) => {
                        if let Some(next) = self.models.get(index + 1) {
                            eprintln!(
                                "task `{}`: {} failed ({error}); trying {}",
                                self.task,
                                model.describe(),
                                next.describe()
                            );
                        }
                        failure = Some(error);
                    }
                }
            }
            Err(failure.unwrap_or(LlmError::Unrouted(self.task)))
        })
    }
}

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
            let routes = config.tasks.routes(task);
            let mut models = Vec::with_capacity(routes.len());
            for route in routes {
                let provider = config.providers.get(&route.provider).ok_or_else(|| {
                    LlmError::Config(format!(
                        "task `{task}` uses unknown provider `{}`",
                        route.provider
                    ))
                })?;
                models.push(provider.adapter.adapter().chat_model(
                    &route.provider,
                    provider,
                    route,
                )?);
            }
            let model: Arc<dyn ChatModel> = match models.len() {
                0 => continue,
                1 => models.remove(0),
                _ => Arc::new(FallbackChain { task, models }),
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
            let embedder =
                provider
                    .adapter
                    .adapter()
                    .embedding_model(&route.provider, provider, route)?;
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

    #[tokio::test]
    async fn a_failing_model_passes_the_request_to_the_next() {
        let chain = FallbackChain {
            task: LlmTask::Extract,
            models: vec![
                Arc::new(ScriptedChatModel::new("down", [])),
                Arc::new(ScriptedChatModel::new("backup", ["{}".to_owned()])),
            ],
        };
        let request = ChatRequest {
            system: String::new(),
            user: String::new(),
            json_schema: None,
            max_tokens: None,
        };
        let response = chain.complete(&request).await.unwrap();
        assert_eq!(response.provider, "backup");
        assert_eq!(chain.describe(), "down, then backup");
        assert!(
            chain.complete(&request).await.is_err(),
            "both are out of answers"
        );
    }

    #[test]
    fn embed_takes_one_model() {
        let mut routes = crate::config::TaskRoutes::default();
        let two = vec![TaskRoute::new("a", "x"), TaskRoute::new("b", "y")];
        assert!(routes.set(LlmTask::Embed, two.clone()).is_err());
        routes.set(LlmTask::Extract, two).unwrap();
        assert_eq!(routes.routes(LlmTask::Extract).len(), 2);
        assert!(routes.uses_provider("b"));
        let old: crate::config::TaskRoutes = serde_json::from_value(
            serde_json::json!({ "extract": { "provider": "a", "model": "x" }, "summarize": null }),
        )
        .unwrap();
        assert_eq!(
            old.extract.len(),
            1,
            "a single route reads as a list of one"
        );
    }

    #[test]
    fn rejects_mismatched_provider_capabilities() {
        let mut config = LlmConfig::default();
        let mut chat_only =
            ProviderConfig::new(crate::config::AdapterId::new("anthropic").unwrap());
        chat_only.api_key = Some("key".to_owned());
        config.providers.insert("cloud".to_owned(), chat_only);
        config.tasks.embed = Some(TaskRoute::new("cloud", "any"));
        assert!(matches!(
            ModelRouter::from_config(&config),
            Err(LlmError::Config(_))
        ));

        config.tasks.embed = Some(TaskRoute::new("missing", "none"));
        assert!(matches!(
            ModelRouter::from_config(&config),
            Err(LlmError::Config(_))
        ));
    }
}
