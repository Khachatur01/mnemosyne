//! Model router: maps each task (extract, embed, summarize, sensitive,
//! conflict check) to a configured provider and model, plus the prompts and
//! answer contracts the ingestion pipeline uses.
//!
//! Providers: Anthropic Messages API, any OpenAI-compatible server (OpenAI,
//! Ollama, vLLM, llama.cpp), and a local hashing embedder that needs no model.

mod anthropic;
mod config;
mod error;
mod hashing;
mod http;
mod model;
mod openai_compatible;
pub mod prompts;
mod router;
mod scripted;

pub use anthropic::{AnthropicChatModel, DEFAULT_ANTHROPIC_BASE_URL};
pub use config::{LlmConfig, ProviderConfig, ProviderKind, TaskRoute, TaskRoutes};
pub use error::LlmError;
pub use hashing::{DEFAULT_HASHING_DIMENSIONS, HashingEmbedder};
pub use model::{ChatModel, ChatRequest, ChatResponse, EmbeddingModel, LlmFuture, LlmTask};
pub use openai_compatible::{OpenAiCompatibleChatModel, OpenAiCompatibleEmbedder};
pub use router::ModelRouter;
pub use scripted::ScriptedChatModel;
