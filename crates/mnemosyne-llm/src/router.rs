use std::collections::BTreeMap;
use std::sync::Arc;

use crate::config::LlmConfig;
use crate::error::LlmError;
use crate::model::{ChatModel, ChatRequest, ChatResponse, EmbeddingModel, LlmFuture, LlmTask};

const CHAT_TASKS: [LlmTask; 2] = [LlmTask::Chat, LlmTask::PrivateChat];
const EMBED_TASKS: [LlmTask; 2] = [LlmTask::Embed, LlmTask::PrivateEmbed];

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

/// Resolves each route to the models configured for it. Routes never borrow
/// from each other, so private text reaches only `private_*` models.
#[derive(Default, Clone)]
pub struct ModelRouter {
    chat_models: BTreeMap<LlmTask, Arc<dyn ChatModel>>,
    embedders: BTreeMap<LlmTask, Arc<dyn EmbeddingModel>>,
}

impl ModelRouter {
    pub fn from_config(config: &LlmConfig) -> Result<Self, LlmError> {
        let mut router = Self::default();
        let provider_for = |task: LlmTask, name: &str| {
            config.providers.get(name).ok_or_else(|| {
                LlmError::Config(format!("route `{task}` uses unknown provider `{name}`"))
            })
        };
        for task in CHAT_TASKS {
            let routes = config.tasks.routes(task);
            let mut models = Vec::with_capacity(routes.len());
            for route in routes {
                let provider = provider_for(task, &route.provider)?;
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
        for task in EMBED_TASKS {
            if let Some(route) = config.tasks.routes(task).first() {
                let provider = provider_for(task, &route.provider)?;
                let embedder =
                    provider
                        .adapter
                        .adapter()
                        .embedding_model(&route.provider, provider, route)?;
                router.embedders.insert(task, embedder);
            }
        }
        Ok(router)
    }

    pub fn with_chat_model(mut self, task: LlmTask, model: Arc<dyn ChatModel>) -> Self {
        self.chat_models.insert(task, model);
        self
    }

    /// Sets the embedding model of `embed`.
    pub fn with_embedder(self, embedder: Arc<dyn EmbeddingModel>) -> Self {
        self.with_embedder_for(LlmTask::Embed, embedder)
    }

    pub fn with_embedder_for(mut self, task: LlmTask, embedder: Arc<dyn EmbeddingModel>) -> Self {
        self.embedders.insert(task, embedder);
        self
    }

    /// The chat models for text from a private or an ordinary space.
    pub fn chat_model(&self, private: bool) -> Result<Arc<dyn ChatModel>, LlmError> {
        let task = LlmTask::chat(private);
        self.chat_models
            .get(&task)
            .cloned()
            .ok_or(LlmError::Unrouted(task))
    }

    /// The embedding model for a private or an ordinary space, if any.
    pub fn embedder(&self, private: bool) -> Option<Arc<dyn EmbeddingModel>> {
        self.embedders.get(&LlmTask::embed(private)).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ProviderConfig, TaskRoute};
    use crate::scripted::ScriptedChatModel;

    #[test]
    fn routes_never_borrow_from_each_other() {
        let router = ModelRouter::default()
            .with_chat_model(LlmTask::Chat, Arc::new(ScriptedChatModel::new("cloud", [])))
            .with_embedder(Arc::new(crate::HashingEmbedder::new(8)));
        assert_eq!(router.chat_model(false).unwrap().describe(), "cloud");
        assert!(matches!(
            router.chat_model(true),
            Err(LlmError::Unrouted(LlmTask::PrivateChat))
        ));
        assert!(router.embedder(false).is_some());
        assert!(router.embedder(true).is_none());
    }

    #[tokio::test]
    async fn a_failing_model_passes_the_request_to_the_next() {
        let chain = FallbackChain {
            task: LlmTask::Chat,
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
        assert!(routes.set(LlmTask::PrivateEmbed, two.clone()).is_err());
        routes.set(LlmTask::Chat, two).unwrap();
        assert_eq!(routes.routes(LlmTask::Chat).len(), 2);
        assert!(routes.uses_provider("b"));
    }

    #[test]
    fn reads_routes_saved_under_the_old_task_names() {
        let old: crate::config::TaskRoutes = serde_json::from_value(serde_json::json!({
            "extract": { "provider": "a", "model": "x" },
            "conflict_check": [{ "provider": "b", "model": "y" }],
            "sensitive": [{ "provider": "local", "model": "z" }],
            "summarize": null,
            "embed": { "provider": "a", "model": "e" }
        }))
        .unwrap();
        assert_eq!(
            old.chat,
            vec![TaskRoute::new("a", "x")],
            "a single route reads as a list of one"
        );
        assert_eq!(old.private_chat, vec![TaskRoute::new("local", "z")]);
        assert_eq!(old.embed, Some(TaskRoute::new("a", "e")));
        assert_eq!(old.private_embed, None);
        let judge_only: crate::config::TaskRoutes = serde_json::from_value(
            serde_json::json!({ "conflict_check": { "provider": "b", "model": "y" } }),
        )
        .unwrap();
        assert_eq!(judge_only.chat, vec![TaskRoute::new("b", "y")]);
        let saved = serde_json::to_value(&old).unwrap();
        assert_eq!(
            serde_json::from_value::<crate::config::TaskRoutes>(saved).unwrap(),
            old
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
