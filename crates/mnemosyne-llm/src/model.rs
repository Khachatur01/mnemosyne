use std::fmt;
use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::LlmError;

pub type LlmFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, LlmError>> + Send + 'a>>;

/// A model route. Chat models read text (extraction, duplicate and conflict
/// checks, merge drafts); embedding models turn text into vectors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmTask {
    /// Reads text. (Was `extract`; `private_chat` and `sensitive` were its
    /// variant for private spaces.)
    #[serde(alias = "extract", alias = "private_chat", alias = "sensitive")]
    Chat,
    /// Vectors: search by meaning, near duplicates. (Was also `private_embed`.)
    #[serde(alias = "private_embed")]
    Embed,
}

impl LlmTask {
    pub const ALL: [Self; 2] = [Self::Chat, Self::Embed];

    pub fn is_embed(self) -> bool {
        self == Self::Embed
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Embed => "embed",
        }
    }
}

impl fmt::Display for LlmTask {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// One single-turn chat completion: a system prompt and one user message.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatRequest {
    pub system: String,
    pub user: String,
    /// JSON Schema the answer must follow, enforced by providers that support
    /// structured output. Callers still validate the answer themselves.
    pub json_schema: Option<Value>,
    pub max_tokens: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatResponse {
    pub text: String,
    /// The configured provider that answered (with fallbacks, not always the first).
    pub provider: String,
    /// The model that produced the answer, as the provider reports it.
    pub model: String,
}

pub trait ChatModel: Send + Sync {
    /// `provider/model`, recorded on extracted entries as provenance.
    fn describe(&self) -> String;

    fn complete<'a>(&'a self, request: &'a ChatRequest) -> LlmFuture<'a, ChatResponse>;
}

pub trait EmbeddingModel: Send + Sync {
    /// `provider/model`; vectors from different embedders are not comparable.
    fn describe(&self) -> String;

    /// One vector per input, in input order.
    fn embed_batch<'a>(&'a self, texts: &'a [String]) -> LlmFuture<'a, Vec<Vec<f32>>>;
}
