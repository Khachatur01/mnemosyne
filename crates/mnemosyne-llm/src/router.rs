use std::collections::BTreeMap;
use std::sync::Arc;

use crate::config::LlmConfig;
use crate::error::LlmError;
use crate::model::{
    AudioInput, ChatModel, ChatRequest, ChatResponse, ConversationReply, ConversationRequest,
    EmbeddingModel, LlmFuture, LlmTask, Transcript, TranscriptionModel,
};

#[derive(Clone)]
struct RoutedCandidate<T> {
    model: T,
    allow_sensitive: bool,
}

fn filter_candidates<T: Clone>(
    task: LlmTask,
    candidates: &[RoutedCandidate<T>],
    sensitive: bool,
) -> Result<Vec<T>, LlmError> {
    if candidates.is_empty() {
        return Err(LlmError::NotConfigured(task));
    }
    let eligible: Vec<T> = candidates
        .iter()
        .filter(|candidate| !sensitive || candidate.allow_sensitive)
        .map(|candidate| candidate.model.clone())
        .collect();
    if eligible.is_empty() {
        return Err(LlmError::SensitiveModelRequired);
    }
    Ok(eligible)
}

async fn try_ordered<M, T>(
    task: LlmTask,
    models: &[Arc<M>],
    describe: impl Fn(&M) -> String,
    mut call: impl FnMut(&Arc<M>) -> LlmFuture<'_, T>,
) -> Result<T, LlmError>
where
    M: ?Sized,
{
    let mut failure = None;
    for (index, model) in models.iter().enumerate() {
        match call(model).await {
            Ok(answer) => return Ok(answer),
            Err(error) => {
                if let Some(next) = models.get(index + 1) {
                    eprintln!(
                        "task `{task}`: {} failed ({error}); trying {}",
                        describe(model),
                        describe(next),
                    );
                }
                failure = Some(error);
            }
        }
    }
    Err(failure.unwrap_or(LlmError::NotConfigured(task)))
}

/// Ordered list of eligible chat models for a single task; tries each in
/// sequence on failure and returns an error if every candidate fails.
#[derive(Clone)]
pub struct FallbackChatModel {
    task: LlmTask,
    models: Vec<Arc<dyn ChatModel>>,
}

impl ChatModel for FallbackChatModel {
    fn describe(&self) -> String {
        self.models
            .iter()
            .map(|model| model.describe())
            .collect::<Vec<_>>()
            .join(", then ")
    }

    fn complete<'a>(&'a self, request: &'a ChatRequest) -> LlmFuture<'a, ChatResponse> {
        Box::pin(try_ordered(
            self.task,
            &self.models,
            |model| model.describe(),
            move |model| model.complete(request),
        ))
    }

    fn converse<'a>(
        &'a self,
        request: &'a ConversationRequest,
    ) -> LlmFuture<'a, ConversationReply> {
        Box::pin(try_ordered(
            self.task,
            &self.models,
            |model| model.describe(),
            move |model| model.converse(request),
        ))
    }
}

/// Ordered list of eligible embedding models; tries each in sequence on failure
/// and returns an error if every candidate fails.
#[derive(Clone)]
pub struct FallbackEmbeddingModel {
    models: Vec<Arc<dyn EmbeddingModel>>,
}

impl EmbeddingModel for FallbackEmbeddingModel {
    fn describe(&self) -> String {
        self.models
            .iter()
            .map(|model| model.describe())
            .collect::<Vec<_>>()
            .join(", then ")
    }

    fn embed_batch<'a>(&'a self, texts: &'a [String]) -> LlmFuture<'a, Vec<Vec<f32>>> {
        Box::pin(try_ordered(
            LlmTask::Embed,
            &self.models,
            |model| model.describe(),
            move |model| model.embed_batch(texts),
        ))
    }
}

/// Ordered list of eligible speech-to-text models; tries each in sequence on
/// failure and returns an error if every candidate fails.
#[derive(Clone)]
pub struct FallbackTranscriptionModel {
    models: Vec<Arc<dyn TranscriptionModel>>,
}

impl TranscriptionModel for FallbackTranscriptionModel {
    fn describe(&self) -> String {
        self.models
            .iter()
            .map(|model| model.describe())
            .collect::<Vec<_>>()
            .join(", then ")
    }

    fn transcribe<'a>(&'a self, audio: &'a AudioInput) -> LlmFuture<'a, Transcript> {
        Box::pin(try_ordered(
            LlmTask::Transcribe,
            &self.models,
            |model| model.describe(),
            move |model| model.transcribe(audio),
        ))
    }
}

/// Resolves each explicit task route to its ordered list of configured models,
/// filtering by `allow_sensitive` when sensitive data is handled.
///
/// There are zero implicit cross-route fallbacks: an empty route always returns
/// [`LlmError::NotConfigured`], and a non-empty route without any provider
/// permitting sensitive data returns [`LlmError::SensitiveModelRequired`].
#[derive(Default, Clone)]
pub struct ModelRouter {
    chat_routes: BTreeMap<LlmTask, Vec<RoutedCandidate<Arc<dyn ChatModel>>>>,
    embed_routes: Vec<RoutedCandidate<Arc<dyn EmbeddingModel>>>,
    transcribe_routes: Vec<RoutedCandidate<Arc<dyn TranscriptionModel>>>,
}

impl ModelRouter {
    pub fn from_config(config: &LlmConfig) -> Result<Self, LlmError> {
        let mut router = Self::default();
        let provider_for = |task: LlmTask, name: &str| {
            config.providers.get(name).ok_or_else(|| {
                LlmError::Config(format!("route `{task}` uses unknown provider `{name}`"))
            })
        };

        for task in LlmTask::ALL {
            let targets = config.tasks.routes(task);
            if task.is_chat() {
                let mut candidates = Vec::with_capacity(targets.len());
                for target in targets {
                    let provider = provider_for(task, &target.provider)?;
                    let model = provider.adapter.adapter().chat_model(
                        &target.provider,
                        provider,
                        target,
                    )?;
                    candidates.push(RoutedCandidate {
                        model,
                        allow_sensitive: provider.allow_sensitive,
                    });
                }
                if !candidates.is_empty() {
                    router.chat_routes.insert(task, candidates);
                }
            } else if task == LlmTask::Embed {
                for target in targets {
                    let provider = provider_for(task, &target.provider)?;
                    let model = provider.adapter.adapter().embedding_model(
                        &target.provider,
                        provider,
                        target,
                    )?;
                    router.embed_routes.push(RoutedCandidate {
                        model,
                        allow_sensitive: provider.allow_sensitive,
                    });
                }
            } else if task == LlmTask::Transcribe {
                for target in targets {
                    let provider = provider_for(task, &target.provider)?;
                    let model = provider.adapter.adapter().transcription_model(
                        &target.provider,
                        provider,
                        target,
                    )?;
                    router.transcribe_routes.push(RoutedCandidate {
                        model,
                        allow_sensitive: provider.allow_sensitive,
                    });
                }
            }
        }
        Ok(router)
    }

    /// Resolves the ordered chat model chain for `task`.
    pub fn chat_for(&self, task: LlmTask, sensitive: bool) -> Result<FallbackChatModel, LlmError> {
        if !task.is_chat() {
            return Err(LlmError::Config(format!(
                "task `{task}` does not use a chat model"
            )));
        }
        let candidates = self
            .chat_routes
            .get(&task)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let models = filter_candidates(task, candidates, sensitive)?;
        Ok(FallbackChatModel { task, models })
    }

    /// Resolves the ordered embedding model chain.
    pub fn embed_for(&self, sensitive: bool) -> Result<FallbackEmbeddingModel, LlmError> {
        let models = filter_candidates(LlmTask::Embed, &self.embed_routes, sensitive)?;
        Ok(FallbackEmbeddingModel { models })
    }

    /// Resolves the ordered transcription model chain.
    pub fn transcribe_for(&self, sensitive: bool) -> Result<FallbackTranscriptionModel, LlmError> {
        let models = filter_candidates(LlmTask::Transcribe, &self.transcribe_routes, sensitive)?;
        Ok(FallbackTranscriptionModel { models })
    }

    /// Replaces the ordered candidate list for a chat task.
    pub fn with_chat_route(
        mut self,
        task: LlmTask,
        candidates: impl IntoIterator<Item = (Arc<dyn ChatModel>, bool)>,
    ) -> Self {
        assert!(task.is_chat(), "task `{task}` is not a chat task");
        let list: Vec<_> = candidates
            .into_iter()
            .map(|(model, allow_sensitive)| RoutedCandidate {
                model,
                allow_sensitive,
            })
            .collect();
        if list.is_empty() {
            self.chat_routes.remove(&task);
        } else {
            self.chat_routes.insert(task, list);
        }
        self
    }

    /// Appends one candidate to the ordered list for a chat task.
    pub fn with_chat_model(
        mut self,
        task: LlmTask,
        model: Arc<dyn ChatModel>,
        allow_sensitive: bool,
    ) -> Self {
        assert!(task.is_chat(), "task `{task}` is not a chat task");
        self.chat_routes
            .entry(task)
            .or_default()
            .push(RoutedCandidate {
                model,
                allow_sensitive,
            });
        self
    }

    /// Replaces the ordered candidate list for `embed`.
    pub fn with_embed_route(
        mut self,
        candidates: impl IntoIterator<Item = (Arc<dyn EmbeddingModel>, bool)>,
    ) -> Self {
        self.embed_routes = candidates
            .into_iter()
            .map(|(model, allow_sensitive)| RoutedCandidate {
                model,
                allow_sensitive,
            })
            .collect();
        self
    }

    /// Appends one candidate to the ordered list for `embed`.
    pub fn with_embedder(
        mut self,
        embedder: Arc<dyn EmbeddingModel>,
        allow_sensitive: bool,
    ) -> Self {
        self.embed_routes.push(RoutedCandidate {
            model: embedder,
            allow_sensitive,
        });
        self
    }

    /// Replaces the ordered candidate list for `transcribe`.
    pub fn with_transcribe_route(
        mut self,
        candidates: impl IntoIterator<Item = (Arc<dyn TranscriptionModel>, bool)>,
    ) -> Self {
        self.transcribe_routes = candidates
            .into_iter()
            .map(|(model, allow_sensitive)| RoutedCandidate {
                model,
                allow_sensitive,
            })
            .collect();
        self
    }

    /// Appends one candidate to the ordered list for `transcribe`.
    pub fn with_transcriber(
        mut self,
        transcriber: Arc<dyn TranscriptionModel>,
        allow_sensitive: bool,
    ) -> Self {
        self.transcribe_routes.push(RoutedCandidate {
            model: transcriber,
            allow_sensitive,
        });
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AdapterId, ModelTarget, ProviderConfig, TaskRoutes};
    use crate::scripted::ScriptedChatModel;

    fn chat_request() -> ChatRequest {
        ChatRequest {
            system: String::new(),
            user: String::new(),
            json_schema: None,
            max_tokens: None,
        }
    }

    #[test]
    fn empty_routes_return_not_configured_without_cross_route_fallback() {
        let router = ModelRouter::default()
            .with_chat_model(
                LlmTask::Ask,
                Arc::new(ScriptedChatModel::new("ask", [])),
                true,
            )
            .with_embedder(Arc::new(crate::HashingEmbedder::new(8)), true);
        assert_eq!(
            router.chat_for(LlmTask::Ask, false).unwrap().describe(),
            "ask"
        );
        assert!(matches!(
            router.chat_for(LlmTask::Analyze, false),
            Err(LlmError::NotConfigured(LlmTask::Analyze))
        ));
        assert!(matches!(
            router.chat_for(LlmTask::Capture, false),
            Err(LlmError::NotConfigured(LlmTask::Capture))
        ));
        assert!(matches!(
            router.chat_for(LlmTask::Plan, false),
            Err(LlmError::NotConfigured(LlmTask::Plan))
        ));
        assert!(matches!(
            router.chat_for(LlmTask::Agent, false),
            Err(LlmError::NotConfigured(LlmTask::Agent))
        ));
        assert!(matches!(
            router.chat_for(LlmTask::Vision, false),
            Err(LlmError::NotConfigured(LlmTask::Vision))
        ));
        assert!(matches!(
            router.transcribe_for(false),
            Err(LlmError::NotConfigured(LlmTask::Transcribe))
        ));
        assert_eq!(router.embed_for(false).unwrap().describe(), "hashing/8");
    }

    #[tokio::test]
    async fn ordered_failover_succeeds_then_errors_when_all_fail() {
        let router = ModelRouter::default().with_chat_route(
            LlmTask::Capture,
            [
                (
                    Arc::new(ScriptedChatModel::new("down", [])) as Arc<dyn ChatModel>,
                    false,
                ),
                (
                    Arc::new(ScriptedChatModel::new("backup", ["{}".to_owned()])),
                    false,
                ),
            ],
        );
        let chain = router.chat_for(LlmTask::Capture, false).unwrap();
        assert_eq!(chain.describe(), "down, then backup");
        let response = chain.complete(&chat_request()).await.unwrap();
        assert_eq!(response.provider, "backup");
        assert!(
            chain.complete(&chat_request()).await.is_err(),
            "when all candidates fail, an explicit error is returned"
        );
    }

    #[test]
    fn ordered_routes_work_for_all_tasks_including_embed() {
        let mut routes = TaskRoutes::default();
        let two = vec![ModelTarget::new("a", "x"), ModelTarget::new("b", "y")];
        routes.set(LlmTask::Embed, two.clone());
        routes.set(LlmTask::Analyze, two);
        assert_eq!(routes.routes(LlmTask::Embed).len(), 2);
        assert_eq!(routes.routes(LlmTask::Analyze).len(), 2);
        assert!(routes.uses_provider("b"));
        routes.set(LlmTask::Analyze, Vec::new());
        assert!(routes.routes(LlmTask::Analyze).is_empty());
    }

    #[test]
    fn allow_sensitive_filters_candidates_regardless_of_adapter() {
        let mut config = LlmConfig::default();
        let mut untrusted = ProviderConfig::new(AdapterId::new("openai-compatible").unwrap());
        untrusted.base_url = Some("http://127.0.0.1:11434/v1".to_owned());
        untrusted.allow_sensitive = false;

        let mut trusted_anthropic = ProviderConfig::new(AdapterId::new("anthropic").unwrap());
        trusted_anthropic.api_key = Some("sk-trusted".to_owned());
        trusted_anthropic.allow_sensitive = true;

        config
            .providers
            .insert("untrusted_fast".to_owned(), untrusted);
        config
            .providers
            .insert("trusted_claude".to_owned(), trusted_anthropic);
        config.tasks.set(
            LlmTask::Ask,
            vec![
                ModelTarget::new("untrusted_fast", "llama-fast"),
                ModelTarget::new("trusted_claude", "claude-sonnet-4"),
            ],
        );
        config.tasks.set(
            LlmTask::Analyze,
            vec![ModelTarget::new("untrusted_fast", "llama-fast")],
        );

        let router = ModelRouter::from_config(&config).unwrap();

        // Normal `ask` starts with `untrusted_fast` and falls back to `trusted_claude`.
        assert_eq!(
            router.chat_for(LlmTask::Ask, false).unwrap().describe(),
            "untrusted_fast/llama-fast, then trusted_claude/claude-sonnet-4"
        );
        // Sensitive `ask` filters to `trusted_claude` even though it uses the `anthropic` adapter.
        assert_eq!(
            router.chat_for(LlmTask::Ask, true).unwrap().describe(),
            "trusted_claude/claude-sonnet-4"
        );
        // `analyze` has only `allow_sensitive: false`, so sensitive mode fails with SensitiveModelRequired.
        assert!(matches!(
            router.chat_for(LlmTask::Analyze, true),
            Err(LlmError::SensitiveModelRequired)
        ));
    }

    #[test]
    fn rejects_mismatched_provider_capabilities() {
        let mut config = LlmConfig::default();
        let mut chat_only = ProviderConfig::new(AdapterId::new("anthropic").unwrap());
        chat_only.api_key = Some("key".to_owned());
        config.providers.insert("cloud".to_owned(), chat_only);
        config.tasks.embed = vec![ModelTarget::new("cloud", "any")];
        assert!(matches!(
            ModelRouter::from_config(&config),
            Err(LlmError::Config(_))
        ));

        config.tasks.embed = vec![ModelTarget::new("missing", "none")];
        assert!(matches!(
            ModelRouter::from_config(&config),
            Err(LlmError::Config(_))
        ));
    }
}
