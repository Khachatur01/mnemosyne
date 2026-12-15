use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde_json::{Value, json};

use crate::config::{ProviderConfig, TaskRoute};
use crate::error::LlmError;
use crate::http::{JsonTransport, join_url};
use crate::model::{ChatModel, ChatRequest, ChatResponse, EmbeddingModel, LlmFuture};

const DEFAULT_MAX_TOKENS: u32 = 8_000;
const EMBEDDING_BATCH_SIZE: usize = 32;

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
            max_tokens: route.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
        })
    }
}

impl ChatModel for OpenAiCompatibleChatModel {
    fn describe(&self) -> String {
        format!("{}/{}", self.endpoint.transport.provider_name, self.model)
    }

    fn complete<'a>(&'a self, request: &'a ChatRequest) -> LlmFuture<'a, ChatResponse> {
        Box::pin(async move {
            let mut body = json!({
                "model": self.model,
                "max_tokens": request.max_tokens.unwrap_or(self.max_tokens),
                "messages": [
                    { "role": "system", "content": request.system },
                    { "role": "user", "content": request.user },
                ],
            });
            if let Some(schema) = &request.json_schema {
                body["response_format"] = json!({
                    "type": "json_schema",
                    "json_schema": { "name": "answer", "schema": schema, "strict": true },
                });
            }
            let response = self.endpoint.post("chat/completions", &body).await?;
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
            let text = message
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let model = response
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or(&self.model)
                .to_owned();
            Ok(ChatResponse { text, model })
        })
    }
}

pub struct OpenAiCompatibleEmbedder {
    endpoint: OpenAiEndpoint,
    model: String,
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
                let body = json!({ "model": self.model, "input": batch });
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
