use std::fmt;
use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::LlmError;

pub type LlmFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, LlmError>> + Send + 'a>>;

/// An explicit model route. Every server operation targets its own route with
/// zero implicit cross-route fallback:
/// - `capture`: extraction and ChangeSet routing (`POST /v1/capture`, `capture_batch`)
/// - `plan`: deterministic retrieval planning (`POST /v1/ask`)
/// - `ask`: cited Q&A synthesis (`POST /v1/ask`)
/// - `analyze`: cited analysis presets (`POST /v1/analyze`)
/// - `agent`: tool-calling assistant (`POST /v1/converse`, Telegram bot)
/// - `vision`: multimodal image/receipt extraction
/// - `transcribe`: speech-to-text (`POST /v1/transcribe`, audio `capture_file`)
/// - `embed`: dense vector embeddings (`search`, `entries`, `capture`)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmTask {
    Capture,
    Plan,
    Ask,
    Analyze,
    Agent,
    Vision,
    Transcribe,
    Embed,
}

impl LlmTask {
    pub const ALL: [Self; 8] = [
        Self::Capture,
        Self::Plan,
        Self::Ask,
        Self::Analyze,
        Self::Agent,
        Self::Vision,
        Self::Transcribe,
        Self::Embed,
    ];

    pub fn is_embed(self) -> bool {
        self == Self::Embed
    }

    /// Whether chat models (with answer length and reasoning) serve it.
    pub fn is_chat(self) -> bool {
        matches!(
            self,
            Self::Capture | Self::Plan | Self::Ask | Self::Analyze | Self::Agent | Self::Vision
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Capture => "capture",
            Self::Plan => "plan",
            Self::Ask => "ask",
            Self::Analyze => "analyze",
            Self::Agent => "agent",
            Self::Vision => "vision",
            Self::Transcribe => "transcribe",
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

/// A tool the model may call: its name, what it does and a JSON Schema of its input.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// One call the model asked for. `id` pairs it with its result.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub input: Value,
}

/// What a tool call gave back, as text (usually JSON).
#[derive(Debug, Clone, PartialEq)]
pub struct ToolResult {
    pub call_id: String,
    pub content: String,
    pub is_error: bool,
}

/// One turn of a conversation.
#[derive(Debug, Clone, PartialEq)]
pub enum ConversationMessage {
    User(String),
    Assistant {
        text: String,
        tool_calls: Vec<ToolCall>,
    },
    /// The results of the previous assistant turn's tool calls.
    ToolResults(Vec<ToolResult>),
}

/// A conversation so far and the tools the model may call next.
#[derive(Debug, Clone, PartialEq)]
pub struct ConversationRequest {
    pub system: String,
    pub messages: Vec<ConversationMessage>,
    pub tools: Vec<ToolSpec>,
    pub max_tokens: Option<u32>,
}

/// The model's next turn: text, tool calls, or both. No tool calls means
/// the model has answered.
#[derive(Debug, Clone, PartialEq)]
pub struct ConversationReply {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub provider: String,
    pub model: String,
}

pub trait ChatModel: Send + Sync {
    /// `provider/model`, recorded on extracted entries as provenance.
    fn describe(&self) -> String;

    fn complete<'a>(&'a self, request: &'a ChatRequest) -> LlmFuture<'a, ChatResponse>;

    /// The next turn of a conversation in which the model may call tools.
    fn converse<'a>(
        &'a self,
        _request: &'a ConversationRequest,
    ) -> LlmFuture<'a, ConversationReply> {
        Box::pin(async move {
            Err(LlmError::Config(format!(
                "{} cannot hold a conversation with tools",
                self.describe()
            )))
        })
    }
}

/// Recorded speech to transcribe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioInput {
    pub bytes: Vec<u8>,
    /// The file's name, whose extension tells most servers the format.
    pub file_name: String,
    pub media_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transcript {
    pub text: String,
    pub provider: String,
    pub model: String,
}

pub trait TranscriptionModel: Send + Sync {
    /// `provider/model`.
    fn describe(&self) -> String;

    fn transcribe<'a>(&'a self, audio: &'a AudioInput) -> LlmFuture<'a, Transcript>;
}

pub trait EmbeddingModel: Send + Sync {
    /// `provider/model`; vectors from different embedders are not comparable.
    fn describe(&self) -> String;

    /// One vector per input, in input order.
    fn embed_batch<'a>(&'a self, texts: &'a [String]) -> LlmFuture<'a, Vec<Vec<f32>>>;
}
