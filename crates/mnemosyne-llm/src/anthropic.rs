use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Map, Value, json};

use std::sync::Arc;

use crate::adapter::{Adapter, AdapterDescriptor, AdapterOption, Requirement};
use crate::config::{ProviderConfig, ReasoningEffort, TaskRoute};
use crate::error::LlmError;
use crate::http::{JsonTransport, join_url};
use crate::model::{ChatModel, ChatRequest, ChatResponse, LlmFuture};

pub const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
const API_VERSION: &str = "2026-10-21";
const SERVER_FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";
const DEFAULT_MAX_TOKENS: u32 = 16_000;
const SERVER_FALLBACKS_OPTION: &str = "server_fallbacks";

static DESCRIPTOR: AdapterDescriptor = AdapterDescriptor {
    id: "anthropic",
    label: "Anthropic Messages API",
    description: "Claude models through the Messages API. Needs an API key.",
    serves_chat: true,
    serves_embeddings: false,
    base_url: Requirement::Optional,
    default_base_url: Some(DEFAULT_ANTHROPIC_BASE_URL),
    api_key: Requirement::Required,
    networked: true,
    max_output_tokens: true,
    reasoning_effort: true,
    dimensions: false,
    options: &[AdapterOption {
        key: SERVER_FALLBACKS_OPTION,
        label: "Server-side fallback",
        description: "When a model declines a request, let the API retry it on its recommended fallback model. Turn off for models without one.",
        default: true,
    }],
};

/// The adapter for the Anthropic Messages API.
pub struct AnthropicAdapter;

impl Adapter for AnthropicAdapter {
    fn descriptor(&self) -> &'static AdapterDescriptor {
        &DESCRIPTOR
    }

    fn chat_model(
        &self,
        provider_name: &str,
        provider: &ProviderConfig,
        route: &TaskRoute,
    ) -> Result<Arc<dyn ChatModel>, LlmError> {
        Ok(Arc::new(AnthropicChatModel::new(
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
            let connection = Connection::new(provider_name, provider)?;
            let body = connection
                .transport
                .get_json(
                    &join_url(&connection.base_url, "v1/models?limit=1000"),
                    &connection.headers,
                )
                .await?;
            // Newest first, as the API lists them.
            connection.transport.listed_model_ids(&body)
        })
    }
}

/// How to reach the API: base URL, transport and the headers every call needs.
struct Connection {
    transport: JsonTransport,
    base_url: String,
    headers: HeaderMap,
}

impl Connection {
    fn new(provider_name: &str, provider: &ProviderConfig) -> Result<Self, LlmError> {
        let api_key = provider.resolve_api_key(provider_name)?.ok_or_else(|| {
            LlmError::Config(format!(
                "provider `{provider_name}` needs `api_key_env` or `api_key_file`"
            ))
        })?;
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            HeaderName::from_static("x-api-key"),
            HeaderValue::from_str(&api_key).map_err(|_| {
                LlmError::Config(format!(
                    "provider `{provider_name}`: API key is not a valid header value"
                ))
            })?,
        );
        headers.insert(
            HeaderName::from_static("anthropic-version"),
            HeaderValue::from_static(API_VERSION),
        );
        Ok(Self {
            transport: JsonTransport::new(
                provider_name,
                provider.timeout_seconds,
                provider.max_retries,
            )?,
            base_url: provider
                .base_url
                .clone()
                .unwrap_or_else(|| DEFAULT_ANTHROPIC_BASE_URL.to_owned()),
            headers,
        })
    }
}

/// Claude through the Messages API (`POST /v1/messages`), one route per instance.
pub struct AnthropicChatModel {
    transport: JsonTransport,
    url: String,
    headers: HeaderMap,
    model: String,
    max_tokens: u32,
    reasoning_effort: Option<ReasoningEffort>,
    server_fallbacks: bool,
}

impl AnthropicChatModel {
    pub fn new(
        provider_name: &str,
        provider: &ProviderConfig,
        route: &TaskRoute,
    ) -> Result<Self, LlmError> {
        let Connection {
            transport,
            base_url,
            mut headers,
        } = Connection::new(provider_name, provider)?;
        let server_fallbacks = provider.option(SERVER_FALLBACKS_OPTION);
        if server_fallbacks {
            headers.insert(
                HeaderName::from_static("anthropic-beta"),
                HeaderValue::from_static(SERVER_FALLBACK_BETA),
            );
        }

        Ok(Self {
            transport,
            url: join_url(&base_url, "v1/messages"),
            headers,
            model: route.model.clone(),
            max_tokens: route.max_output_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
            reasoning_effort: route.reasoning_effort,
            server_fallbacks,
        })
    }

    fn request_body(&self, request: &ChatRequest) -> Value {
        let mut body = json!({
            "model": self.model,
            "max_tokens": request.max_tokens.unwrap_or(self.max_tokens),
            "system": request.system,
            "messages": [{ "role": "user", "content": request.user }],
        });
        let mut output_config = Map::new();
        if let Some(schema) = &request.json_schema {
            output_config.insert(
                "format".to_owned(),
                json!({ "type": "json_schema", "schema": schema }),
            );
        }
        if let Some(effort) = self.reasoning_effort {
            output_config.insert(
                "effort".to_owned(),
                Value::String(effort.as_str().to_owned()),
            );
        }
        if !output_config.is_empty() {
            body["output_config"] = Value::Object(output_config);
        }
        if self.server_fallbacks {
            body["fallbacks"] = Value::String("default".to_owned());
        }
        body
    }

    fn parse_response(&self, response: &Value) -> Result<ChatResponse, LlmError> {
        let provider = self.transport.provider_name.clone();
        match response.get("stop_reason").and_then(Value::as_str) {
            Some("refusal") => return Err(LlmError::Refusal { provider }),
            Some("max_tokens") => return Err(LlmError::Truncated { provider }),
            _ => {}
        }
        let content = response
            .get("content")
            .and_then(Value::as_array)
            .ok_or_else(|| self.transport.invalid_response("missing `content` array"))?;
        let text: String = content
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect();
        let model = response
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or(&self.model)
            .to_owned();
        Ok(ChatResponse {
            text,
            provider: self.transport.provider_name.clone(),
            model,
        })
    }
}

impl ChatModel for AnthropicChatModel {
    fn describe(&self) -> String {
        format!("{}/{}", self.transport.provider_name, self.model)
    }

    fn complete<'a>(&'a self, request: &'a ChatRequest) -> LlmFuture<'a, ChatResponse> {
        Box::pin(async move {
            let body = self.request_body(request);
            let response = self
                .transport
                .post_json(&self.url, &self.headers, &body)
                .await?;
            self.parse_response(&response)
        })
    }
}
