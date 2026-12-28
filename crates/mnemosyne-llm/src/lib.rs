//! Model router: maps each route (chat and embeddings) to configured
//! providers and models, plus the prompts and answer contracts the ingestion
//! pipeline uses.
//!
//! Providers sit behind adapters (see [`Adapter`]); the rest of the service
//! uses only generic concepts. This build has adapters for any
//! OpenAI-compatible server and the Anthropic Messages API. `HashingEmbedder`
//! and `ScriptedChatModel` are test doubles, not providers.

mod adapter;
pub mod agent;
pub mod analyze;
mod anthropic;
pub mod capture;
mod config;
mod error;
mod hashing;
mod http;
mod model;
mod openai_compatible;
pub mod prompts;
mod router;
mod scripted;

pub use adapter::{
    ADAPTERS, Adapter, AdapterDescriptor, AdapterOption, Requirement, adapter_descriptors,
    check_provider, check_route, find_adapter,
};
pub use anthropic::{AnthropicChatModel, DEFAULT_ANTHROPIC_BASE_URL};
pub use config::{
    AdapterId, LlmConfig, ModelTarget, ProviderConfig, ReasoningEffort, TaskRoute, TaskRoutes,
};
pub use error::LlmError;
pub use hashing::{DEFAULT_HASHING_DIMENSIONS, HashingEmbedder};
pub use http::CONNECT_TIMEOUT_SECONDS;
pub use model::{
    AudioInput, ChatModel, ChatRequest, ChatResponse, ConversationMessage, ConversationReply,
    ConversationRequest, EmbeddingModel, LlmFuture, LlmTask, ToolCall, ToolResult, ToolSpec,
    Transcript, TranscriptionModel,
};
pub use openai_compatible::{
    OpenAiCompatibleChatModel, OpenAiCompatibleEmbedder, OpenAiCompatibleTranscriber,
};
pub use router::{
    FallbackChatModel, FallbackEmbeddingModel, FallbackTranscriptionModel, ModelRouter,
};
pub use scripted::{ScriptedChatModel, ScriptedReaderAndJudge, ScriptedTranscriber};
