use std::sync::Arc;

use crate::config::LlmConfig;
use crate::error::LlmError;
use crate::model::{
    ChatModel, ChatRequest, ChatResponse, ConversationReply, ConversationRequest, EmbeddingModel,
    LlmFuture, LlmTask,
};

use crate::model::{AudioInput, Transcript, TranscriptionModel};

/// Speech-to-text models in order, like [`FallbackChain`].
struct TranscriberChain {
    models: Vec<Arc<dyn TranscriptionModel>>,
}

impl TranscriptionModel for TranscriberChain {
    fn describe(&self) -> String {
        self.models
            .iter()
            .map(|model| model.describe())
            .collect::<Vec<_>>()
            .join(", then ")
    }

    fn transcribe<'a>(&'a self, audio: &'a AudioInput) -> LlmFuture<'a, Transcript> {
        Box::pin(async move {
            let mut failure = None;
            for (index, model) in self.models.iter().enumerate() {
                match model.transcribe(audio).await {
                    Ok(transcript) => return Ok(transcript),
                    Err(error) => {
                        if let Some(next) = self.models.get(index + 1) {
                            eprintln!(
                                "task `transcribe`: {} failed ({error}); trying {}",
                                model.describe(),
                                next.describe()
                            );
                        }
                        failure = Some(error);
                    }
                }
            }
            Err(failure.unwrap_or(LlmError::Unrouted(LlmTask::Transcribe)))
        })
    }
}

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
        Box::pin(self.first_answer(move |model| model.complete(request)))
    }

    fn converse<'a>(
        &'a self,
        request: &'a ConversationRequest,
    ) -> LlmFuture<'a, ConversationReply> {
        Box::pin(self.first_answer(move |model| model.converse(request)))
    }
}

impl FallbackChain {
    async fn first_answer<'a, T>(
        &'a self,
        ask: impl Fn(&'a Arc<dyn ChatModel>) -> LlmFuture<'a, T>,
    ) -> Result<T, LlmError> {
        let mut failure = None;
        for (index, model) in self.models.iter().enumerate() {
            match ask(model).await {
                Ok(answer) => return Ok(answer),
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
    }
}

/// Resolves each route to the models configured for it.
#[derive(Default, Clone)]
pub struct ModelRouter {
    chat_model: Option<Arc<dyn ChatModel>>,
    sensitive_chat_model: Option<Arc<dyn ChatModel>>,
    agent_model: Option<Arc<dyn ChatModel>>,
    embedder: Option<Arc<dyn EmbeddingModel>>,
    transcriber: Option<Arc<dyn TranscriptionModel>>,
}

impl ModelRouter {
    pub fn from_config(config: &LlmConfig) -> Result<Self, LlmError> {
        let mut router = Self::default();
        let provider_for = |task: LlmTask, name: &str| {
            config.providers.get(name).ok_or_else(|| {
                LlmError::Config(format!("route `{task}` uses unknown provider `{name}`"))
            })
        };
        let chat_models = |task: LlmTask| -> Result<Option<Arc<dyn ChatModel>>, LlmError> {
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
            Ok(match models.len() {
                0 => None,
                1 => Some(models.remove(0)),
                _ => Some(Arc::new(FallbackChain { task, models })),
            })
        };
        router.chat_model = chat_models(LlmTask::Chat)?;
        router.sensitive_chat_model = chat_models(LlmTask::SensitiveChat)?;
        router.agent_model = chat_models(LlmTask::Agent)?;
        if let Some(route) = config.tasks.routes(LlmTask::Embed).first() {
            let provider = provider_for(LlmTask::Embed, &route.provider)?;
            router.embedder = Some(provider.adapter.adapter().embedding_model(
                &route.provider,
                provider,
                route,
            )?);
        }
        let mut transcribers = Vec::new();
        for route in config.tasks.routes(LlmTask::Transcribe) {
            let provider = provider_for(LlmTask::Transcribe, &route.provider)?;
            transcribers.push(provider.adapter.adapter().transcription_model(
                &route.provider,
                provider,
                route,
            )?);
        }
        router.transcriber = match transcribers.len() {
            0 => None,
            1 => Some(transcribers.remove(0)),
            _ => Some(Arc::new(TranscriberChain {
                models: transcribers,
            })),
        };
        Ok(router)
    }

    pub fn with_transcriber(mut self, transcriber: Arc<dyn TranscriptionModel>) -> Self {
        self.transcriber = Some(transcriber);
        self
    }

    /// The speech-to-text models, in fallback order.
    pub fn transcriber(&self) -> Result<Arc<dyn TranscriptionModel>, LlmError> {
        self.transcriber
            .clone()
            .ok_or(LlmError::Unrouted(LlmTask::Transcribe))
    }

    pub fn with_chat_model(mut self, model: Arc<dyn ChatModel>) -> Self {
        self.chat_model = Some(model);
        self
    }

    pub fn with_sensitive_chat_model(mut self, model: Arc<dyn ChatModel>) -> Self {
        self.sensitive_chat_model = Some(model);
        self
    }

    pub fn with_agent_model(mut self, model: Arc<dyn ChatModel>) -> Self {
        self.agent_model = Some(model);
        self
    }

    pub fn with_embedder(mut self, embedder: Arc<dyn EmbeddingModel>) -> Self {
        self.embedder = Some(embedder);
        self
    }

    /// The chat models, in fallback order.
    pub fn chat_model(&self) -> Result<Arc<dyn ChatModel>, LlmError> {
        self.chat_model
            .clone()
            .ok_or(LlmError::Unrouted(LlmTask::Chat))
    }

    /// The local/self-hosted chat models for sensitive data; NEVER falls back to `chat`.
    pub fn sensitive_chat_model(&self) -> Result<Arc<dyn ChatModel>, LlmError> {
        self.sensitive_chat_model
            .clone()
            .ok_or(LlmError::Unrouted(LlmTask::SensitiveChat))
    }

    /// The models that hold conversations: the `agent` route, else `chat`.
    pub fn agent_model(&self) -> Result<Arc<dyn ChatModel>, LlmError> {
        self.agent_model
            .clone()
            .or_else(|| self.chat_model.clone())
            .ok_or(LlmError::Unrouted(LlmTask::Agent))
    }

    /// The embedding model, if any.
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
    fn an_unrouted_chat_is_an_error() {
        let router = ModelRouter::default().with_embedder(Arc::new(crate::HashingEmbedder::new(8)));
        assert!(matches!(
            router.chat_model(),
            Err(LlmError::Unrouted(LlmTask::Chat))
        ));
        assert!(router.embedder().is_some());
        let router = router.with_chat_model(Arc::new(ScriptedChatModel::new("cloud", [])));
        assert_eq!(router.chat_model().unwrap().describe(), "cloud");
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
        routes.set(LlmTask::Chat, two).unwrap();
        assert_eq!(routes.routes(LlmTask::Chat).len(), 2);
        assert!(routes.uses_provider("b"));
    }

    #[test]
    fn reads_routes_saved_under_the_old_task_names() {
        let old: crate::config::TaskRoutes = serde_json::from_value(serde_json::json!({
            "extract": { "provider": "a", "model": "x" },
            "conflict_check": [{ "provider": "b", "model": "y" }],
            "summarize": null,
            "embed": { "provider": "a", "model": "e" }
        }))
        .unwrap();
        assert_eq!(
            old.chat,
            vec![TaskRoute::new("a", "x")],
            "a single route reads as a list of one"
        );
        assert_eq!(old.embed, Some(TaskRoute::new("a", "e")));
        let private: crate::config::TaskRoutes = serde_json::from_value(serde_json::json!({
            "chat": [{ "provider": "cloud", "model": "x" }],
            "sensitive": [{ "provider": "local", "model": "z" }],
            "embed": { "provider": "cloud", "model": "e" },
            "private_embed": { "provider": "local", "model": "v" }
        }))
        .unwrap();
        assert_eq!(
            (private.chat, private.embed),
            (
                vec![TaskRoute::new("local", "z")],
                Some(TaskRoute::new("local", "v"))
            ),
            "the routes chosen for private data win"
        );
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

    #[test]
    fn sensitive_chat_never_falls_back_to_chat() {
        let router =
            ModelRouter::default().with_chat_model(Arc::new(ScriptedChatModel::new("cloud", [])));
        assert!(matches!(
            router.sensitive_chat_model(),
            Err(LlmError::Unrouted(LlmTask::SensitiveChat))
        ));

        let router = router
            .with_sensitive_chat_model(Arc::new(ScriptedChatModel::new("local-sensitive", [])));
        assert_eq!(
            router.sensitive_chat_model().unwrap().describe(),
            "local-sensitive"
        );
        assert_eq!(router.chat_model().unwrap().describe(), "cloud");

        // Cloud-only anthropic adapter cannot be routed to sensitive_chat.
        let mut config = LlmConfig::default();
        let mut cloud = ProviderConfig::new(crate::config::AdapterId::new("anthropic").unwrap());
        cloud.api_key = Some("key".to_owned());
        config.providers.insert("cloud".to_owned(), cloud);
        let route = TaskRoute::new("cloud", "claude-opus-5-5");
        assert!(
            crate::check_route(
                LlmTask::SensitiveChat,
                &route,
                config.providers.get("cloud").unwrap()
            )
            .is_err()
        );
    }
}
