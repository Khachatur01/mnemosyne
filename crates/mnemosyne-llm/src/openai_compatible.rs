use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde_json::{Value, json};

use std::sync::Arc;

use crate::adapter::{Adapter, AdapterDescriptor, Requirement};
use crate::config::{ProviderConfig, ReasoningEffort, TaskRoute};
use crate::error::LlmError;
use crate::http::{JsonTransport, join_url};
use crate::model::{AudioInput, Transcript, TranscriptionModel};
use crate::model::{
    ChatModel, ChatRequest, ChatResponse, ConversationMessage, ConversationReply,
    ConversationRequest, EmbeddingModel, LlmFuture, ToolCall,
};

const DEFAULT_MAX_TOKENS: u32 = 8_000;
const EMBEDDING_BATCH_SIZE: usize = 32;

static DESCRIPTOR: AdapterDescriptor = AdapterDescriptor {
    id: "openai-compatible",
    label: "OpenAI-compatible server",
    description: "Any server with `/chat/completions`, `/embeddings` or `/audio/transcriptions`: hosted APIs or local ones such as Ollama, vLLM, llama.cpp and whisper.cpp. The base URL includes the API prefix, such as `http://127.0.0.1:11434/v1`.",
    serves_chat: true,
    serves_embeddings: true,
    serves_transcription: true,
    base_url: Requirement::Required,
    default_base_url: None,
    api_key: Requirement::Optional,
    networked: true,
    self_hosted_capable: true,
    max_output_tokens: true,
    reasoning_effort: true,
    dimensions: true,
    options: &[],
};

/// The adapter for OpenAI-compatible servers.
pub struct OpenAiCompatibleAdapter;

impl Adapter for OpenAiCompatibleAdapter {
    fn descriptor(&self) -> &'static AdapterDescriptor {
        &DESCRIPTOR
    }

    fn chat_model(
        &self,
        provider_name: &str,
        provider: &ProviderConfig,
        route: &TaskRoute,
    ) -> Result<Arc<dyn ChatModel>, LlmError> {
        Ok(Arc::new(OpenAiCompatibleChatModel::new(
            provider_name,
            provider,
            route,
        )?))
    }

    fn transcription_model(
        &self,
        provider_name: &str,
        provider: &ProviderConfig,
        route: &TaskRoute,
    ) -> Result<Arc<dyn TranscriptionModel>, LlmError> {
        Ok(Arc::new(OpenAiCompatibleTranscriber {
            endpoint: OpenAiEndpoint::new(provider_name, provider)?,
            model: route.model.clone(),
        }))
    }

    fn embedding_model(
        &self,
        provider_name: &str,
        provider: &ProviderConfig,
        route: &TaskRoute,
    ) -> Result<Arc<dyn EmbeddingModel>, LlmError> {
        Ok(Arc::new(OpenAiCompatibleEmbedder::new(
            provider_name,
            provider,
            route,
        )?))
    }

    fn list_models<'a>(
        &'a self,
        provider_name: &'a str,
        provider: &'a ProviderConfig,
    ) -> LlmFuture<'a, Vec<String>> {
        Box::pin(async move {
            let endpoint = OpenAiEndpoint::new(provider_name, provider)?;
            let body = endpoint
                .transport
                .get_json(&join_url(&endpoint.base_url, "models"), &endpoint.headers)
                .await?;
            let mut models = endpoint.transport.listed_model_ids(&body)?;
            models.sort();
            Ok(models)
        })
    }
}

/// The `reasoning_effort` value these servers accept (they have no `max`).
fn wire_effort(effort: ReasoningEffort) -> &'static str {
    match effort {
        ReasoningEffort::Low => "low",
        ReasoningEffort::Medium => "medium",
        ReasoningEffort::High | ReasoningEffort::Max => "high",
    }
}

/// Shared connection details for an OpenAI-compatible server (OpenAI, Ollama,
/// vLLM, llama.cpp). `base_url` includes the API prefix, e.g. `…/v1`.
struct OpenAiEndpoint {
    transport: JsonTransport,
    base_url: String,
    headers: HeaderMap,
}

impl OpenAiEndpoint {
    fn new(provider_name: &str, provider: &ProviderConfig) -> Result<Self, LlmError> {
        let base_url = provider.base_url.clone().ok_or_else(|| {
            LlmError::Config(format!(
                "provider `{provider_name}` (openai-compatible) needs `base_url`"
            ))
        })?;
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some(api_key) = provider.resolve_api_key(provider_name)? {
            headers.insert(
                AUTHORIZATION,
                HeaderValue::from_str(&format!("Bearer {api_key}")).map_err(|_| {
                    LlmError::Config(format!(
                        "provider `{provider_name}`: API key is not a valid header value"
                    ))
                })?,
            );
        }
        Ok(Self {
            transport: JsonTransport::new(
                provider_name,
                provider.timeout_seconds,
                provider.max_retries,
            )?,
            base_url,
            headers,
        })
    }

    async fn post(&self, path: &str, body: &Value) -> Result<Value, LlmError> {
        self.transport
            .post_json(&join_url(&self.base_url, path), &self.headers, body)
            .await
    }
}

pub struct OpenAiCompatibleChatModel {
    endpoint: OpenAiEndpoint,
    model: String,
    max_tokens: u32,
    reasoning_effort: Option<ReasoningEffort>,
}

impl OpenAiCompatibleChatModel {
    pub fn new(
        provider_name: &str,
        provider: &ProviderConfig,
        route: &TaskRoute,
    ) -> Result<Self, LlmError> {
        Ok(Self {
            endpoint: OpenAiEndpoint::new(provider_name, provider)?,
            model: route.model.clone(),
            max_tokens: route.max_output_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
            reasoning_effort: route.reasoning_effort,
        })
    }
}

impl OpenAiCompatibleChatModel {
    fn base_body(&self, max_tokens: Option<u32>, messages: Vec<Value>) -> Value {
        let mut body = json!({
            "model": self.model,
            "max_tokens": max_tokens.unwrap_or(self.max_tokens),
            "messages": messages,
        });
        if let Some(effort) = self.reasoning_effort {
            body["reasoning_effort"] = Value::String(wire_effort(effort).to_owned());
        }
        body
    }

    /// Sends the request; gives the answer's `message` and the model name.
    async fn ask(&self, body: &Value) -> Result<(Value, String), LlmError> {
        let response = self.endpoint.post("chat/completions", body).await?;
        let transport = &self.endpoint.transport;
        let choice = response
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
            .ok_or_else(|| transport.invalid_response("missing `choices[0]`"))?;
        if choice.get("finish_reason").and_then(Value::as_str) == Some("length") {
            return Err(LlmError::Truncated {
                provider: transport.provider_name.clone(),
            });
        }
        let message = choice
            .get("message")
            .ok_or_else(|| transport.invalid_response("missing `message`"))?;
        if let Some(refusal) = message.get("refusal").and_then(Value::as_str)
            && !refusal.is_empty()
        {
            return Err(LlmError::Refusal {
                provider: transport.provider_name.clone(),
            });
        }
        let model = response
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or(&self.model)
            .to_owned();
        Ok((message.clone(), model))
    }
}

/// A conversation in the chat-completions shape.
fn wire_messages(request: &ConversationRequest) -> Vec<Value> {
    let mut messages = vec![json!({ "role": "system", "content": request.system })];
    for message in &request.messages {
        match message {
            ConversationMessage::User(text) => {
                messages.push(json!({ "role": "user", "content": text }));
            }
            ConversationMessage::Assistant { text, tool_calls } => {
                let mut wire = json!({ "role": "assistant", "content": text });
                if !tool_calls.is_empty() {
                    wire["tool_calls"] = tool_calls
                        .iter()
                        .map(|call| {
                            json!({
                                "id": call.id,
                                "type": "function",
                                "function": { "name": call.name, "arguments": call.input.to_string() },
                            })
                        })
                        .collect();
                }
                messages.push(wire);
            }
            ConversationMessage::ToolResults(results) => {
                messages.extend(results.iter().map(|result| {
                    json!({ "role": "tool", "tool_call_id": result.call_id, "content": result.content })
                }));
            }
        }
    }
    messages
}

/// The tool calls of an answer. Arguments that are not JSON are passed on
/// as a string, so the call fails at the tool and the model can try again.
fn tool_calls_of(message: &Value) -> Vec<ToolCall> {
    let Some(calls) = message.get("tool_calls").and_then(Value::as_array) else {
        return Vec::new();
    };
    calls
        .iter()
        .enumerate()
        .filter_map(|(index, call)| {
            let function = call.get("function")?;
            let name = function.get("name")?.as_str()?.to_owned();
            let arguments = match function.get("arguments") {
                Some(Value::String(raw)) if raw.trim().is_empty() => json!({}),
                Some(Value::String(raw)) => {
                    serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.clone()))
                }
                Some(object @ Value::Object(_)) => object.clone(),
                _ => json!({}),
            };
            let id = call
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map_or_else(|| format!("call_{index}"), str::to_owned);
            Some(ToolCall {
                id,
                name,
                input: arguments,
            })
        })
        .collect()
}

impl ChatModel for OpenAiCompatibleChatModel {
    fn describe(&self) -> String {
        format!("{}/{}", self.endpoint.transport.provider_name, self.model)
    }

    fn complete<'a>(&'a self, request: &'a ChatRequest) -> LlmFuture<'a, ChatResponse> {
        Box::pin(async move {
            let mut body = self.base_body(
                request.max_tokens,
                vec![
                    json!({ "role": "system", "content": request.system }),
                    json!({ "role": "user", "content": request.user }),
                ],
            );
            if let Some(schema) = &request.json_schema {
                body["response_format"] = json!({
                    "type": "json_schema",
                    "json_schema": { "name": "answer", "schema": schema, "strict": true },
                });
            }
            let (message, model) = self.ask(&body).await?;
            Ok(ChatResponse {
                text: message
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                provider: self.endpoint.transport.provider_name.clone(),
                model,
            })
        })
    }

    fn converse<'a>(
        &'a self,
        request: &'a ConversationRequest,
    ) -> LlmFuture<'a, ConversationReply> {
        Box::pin(async move {
            let mut body = self.base_body(request.max_tokens, wire_messages(request));
            if !request.tools.is_empty() {
                body["tools"] = request
                    .tools
                    .iter()
                    .map(|tool| {
                        json!({
                            "type": "function",
                            "function": {
                                "name": tool.name,
                                "description": tool.description,
                                "parameters": tool.input_schema,
                            },
                        })
                    })
                    .collect();
            }
            let (message, model) = self.ask(&body).await?;
            Ok(ConversationReply {
                text: message
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                tool_calls: tool_calls_of(&message),
                provider: self.endpoint.transport.provider_name.clone(),
                model,
            })
        })
    }
}

pub struct OpenAiCompatibleEmbedder {
    endpoint: OpenAiEndpoint,
    model: String,
    dimensions: Option<usize>,
}

impl OpenAiCompatibleEmbedder {
    pub fn new(
        provider_name: &str,
        provider: &ProviderConfig,
        route: &TaskRoute,
    ) -> Result<Self, LlmError> {
        Ok(Self {
            endpoint: OpenAiEndpoint::new(provider_name, provider)?,
            model: route.model.clone(),
            dimensions: route.dimensions,
        })
    }
}

impl EmbeddingModel for OpenAiCompatibleEmbedder {
    fn describe(&self) -> String {
        format!("{}/{}", self.endpoint.transport.provider_name, self.model)
    }

    fn embed_batch<'a>(&'a self, texts: &'a [String]) -> LlmFuture<'a, Vec<Vec<f32>>> {
        Box::pin(async move {
            let transport = &self.endpoint.transport;
            let mut vectors = Vec::with_capacity(texts.len());
            for batch in texts.chunks(EMBEDDING_BATCH_SIZE) {
                let mut body = json!({ "model": self.model, "input": batch });
                if let Some(dimensions) = self.dimensions {
                    body["dimensions"] = json!(dimensions);
                }
                let response = self.endpoint.post("embeddings", &body).await?;
                let data = response
                    .get("data")
                    .and_then(Value::as_array)
                    .ok_or_else(|| transport.invalid_response("missing `data` array"))?;
                let mut indexed = Vec::with_capacity(data.len());
                for (position, item) in data.iter().enumerate() {
                    let index = item
                        .get("index")
                        .and_then(Value::as_u64)
                        .map_or(position, |index| index as usize);
                    let vector: Vec<f32> = item
                        .get("embedding")
                        .and_then(Value::as_array)
                        .ok_or_else(|| transport.invalid_response("missing `embedding`"))?
                        .iter()
                        .map(|number| number.as_f64().map(|value| value as f32))
                        .collect::<Option<_>>()
                        .ok_or_else(|| transport.invalid_response("non-numeric embedding"))?;
                    indexed.push((index, vector));
                }
                if indexed.len() != batch.len() {
                    return Err(transport.invalid_response(format!(
                        "expected {} embeddings, got {}",
                        batch.len(),
                        indexed.len()
                    )));
                }
                indexed.sort_by_key(|(index, _)| *index);
                vectors.extend(indexed.into_iter().map(|(_, vector)| vector));
            }
            Ok(vectors)
        })
    }
}

/// Speech to text through `/audio/transcriptions` (OpenAI, Groq,
/// whisper.cpp's server, speaches).
pub struct OpenAiCompatibleTranscriber {
    endpoint: OpenAiEndpoint,
    model: String,
}

impl TranscriptionModel for OpenAiCompatibleTranscriber {
    fn describe(&self) -> String {
        format!("{}/{}", self.endpoint.transport.provider_name, self.model)
    }

    fn transcribe<'a>(&'a self, audio: &'a AudioInput) -> LlmFuture<'a, Transcript> {
        Box::pin(async move {
            let transport = &self.endpoint.transport;
            // The form sets its own content type.
            let mut headers = self.endpoint.headers.clone();
            headers.remove(CONTENT_TYPE);
            let form = || {
                let file = reqwest::multipart::Part::bytes(audio.bytes.clone())
                    .file_name(audio.file_name.clone())
                    .mime_str(&audio.media_type)
                    .map_err(|error| {
                        LlmError::Config(format!("media type `{}`: {error}", audio.media_type))
                    })?;
                Ok(reqwest::multipart::Form::new()
                    .part("file", file)
                    .text("model", self.model.clone())
                    .text("response_format", "json"))
            };
            let response = transport
                .post_multipart(
                    &join_url(&self.endpoint.base_url, "audio/transcriptions"),
                    &headers,
                    form,
                )
                .await?;
            let text = response
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| transport.invalid_response("missing `text`"))?;
            Ok(Transcript {
                text: text.trim().to_owned(),
                provider: transport.provider_name.clone(),
                model: self.model.clone(),
            })
        })
    }
}
