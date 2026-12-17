use std::time::Duration;

use reqwest::header::{HeaderMap, RETRY_AFTER};
use serde_json::Value;

use crate::error::LlmError;

const INITIAL_BACKOFF: Duration = Duration::from_millis(500);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
const MAX_ERROR_BODY_CHARS: usize = 2000;
/// Reaching a provider gives up after this long, even when answers may take
/// as long as they need: a server that is down is reported at once.
pub const CONNECT_TIMEOUT_SECONDS: u64 = 30;

/// JSON-over-HTTP transport shared by the providers: one client per provider,
/// bounded retries with exponential backoff for transient failures.
pub(crate) struct JsonTransport {
    pub(crate) provider_name: String,
    client: reqwest::Client,
    timeout_seconds: Option<u64>,
    max_retries: u32,
}

impl JsonTransport {
    pub(crate) fn new(
        provider_name: &str,
        timeout_seconds: Option<u64>,
        max_retries: u32,
    ) -> Result<Self, LlmError> {
        let timeout_seconds = timeout_seconds.map(|seconds| seconds.max(1));
        let mut builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(CONNECT_TIMEOUT_SECONDS));
        if let Some(seconds) = timeout_seconds {
            builder = builder.timeout(Duration::from_secs(seconds));
        }
        let client = builder
            .build()
            .map_err(|error| LlmError::Config(format!("HTTP client: {error}")))?;
        Ok(Self {
            provider_name: provider_name.to_owned(),
            client,
            timeout_seconds,
            max_retries,
        })
    }

    pub(crate) async fn post_json(
        &self,
        url: &str,
        headers: &HeaderMap,
        body: &Value,
    ) -> Result<Value, LlmError> {
        let mut attempt = 0u32;
        loop {
            let (outcome, retry_after) = self.post_once(url, headers, body).await;
            match outcome {
                Err(error) if error.is_transient() && attempt < self.max_retries => {
                    let backoff = retry_after
                        .unwrap_or(INITIAL_BACKOFF * 2u32.pow(attempt))
                        .min(MAX_BACKOFF);
                    tokio::time::sleep(backoff).await;
                    attempt += 1;
                }
                other => return other,
            }
        }
    }

    /// Posts a multipart form, built afresh for each attempt.
    pub(crate) async fn post_multipart(
        &self,
        url: &str,
        headers: &HeaderMap,
        form: impl Fn() -> Result<reqwest::multipart::Form, LlmError>,
    ) -> Result<Value, LlmError> {
        let mut attempt = 0u32;
        loop {
            let (outcome, retry_after) = match self
                .client
                .post(url)
                .headers(headers.clone())
                .multipart(form()?)
                .send()
                .await
            {
                Ok(response) => self.read_response(response).await,
                Err(error) => (Err(self.transport_error(error)), None),
            };
            match outcome {
                Err(error) if error.is_transient() && attempt < self.max_retries => {
                    let backoff = retry_after
                        .unwrap_or(INITIAL_BACKOFF * 2u32.pow(attempt))
                        .min(MAX_BACKOFF);
                    tokio::time::sleep(backoff).await;
                    attempt += 1;
                }
                other => return other,
            }
        }
    }

    /// One GET without retries: listings are asked for by a person waiting.
    pub(crate) async fn get_json(&self, url: &str, headers: &HeaderMap) -> Result<Value, LlmError> {
        match self.client.get(url).headers(headers.clone()).send().await {
            Ok(response) => self.read_response(response).await.0,
            Err(error) => Err(self.transport_error(error)),
        }
    }

    async fn post_once(
        &self,
        url: &str,
        headers: &HeaderMap,
        body: &Value,
    ) -> (Result<Value, LlmError>, Option<Duration>) {
        match self
            .client
            .post(url)
            .headers(headers.clone())
            .json(body)
            .send()
            .await
        {
            Ok(response) => self.read_response(response).await,
            Err(error) => (Err(self.transport_error(error)), None),
        }
    }

    async fn read_response(
        &self,
        response: reqwest::Response,
    ) -> (Result<Value, LlmError>, Option<Duration>) {
        let status = response.status();
        let retry_after = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|text| text.trim().parse::<u64>().ok())
            .map(Duration::from_secs);
        let text = match response.text().await {
            Ok(text) => text,
            Err(error) => return (Err(self.transport_error(error)), retry_after),
        };
        if !status.is_success() {
            let body: String = text.chars().take(MAX_ERROR_BODY_CHARS).collect();
            return (
                Err(LlmError::Status {
                    provider: self.provider_name.clone(),
                    status: status.as_u16(),
                    body,
                }),
                retry_after,
            );
        }
        let parsed = serde_json::from_str(&text).map_err(|error| LlmError::InvalidResponse {
            provider: self.provider_name.clone(),
            message: format!("body is not JSON: {error}"),
        });
        (parsed, retry_after)
    }

    fn transport_error(&self, error: reqwest::Error) -> LlmError {
        if let (true, false, Some(seconds)) =
            (error.is_timeout(), error.is_connect(), self.timeout_seconds)
        {
            return LlmError::TimedOut {
                provider: self.provider_name.clone(),
                seconds,
            };
        }
        LlmError::Transport {
            provider: self.provider_name.clone(),
            message: error.to_string(),
        }
    }

    /// Model ids from a `{"data": [{"id": ...}, ...]}` listing, the shape
    /// both OpenAI-compatible servers and the Messages API use.
    pub(crate) fn listed_model_ids(&self, body: &Value) -> Result<Vec<String>, LlmError> {
        let listed = body["data"]
            .as_array()
            .ok_or_else(|| self.invalid_response("model listing has no `data` array"))?;
        Ok(listed
            .iter()
            .filter_map(|model| model["id"].as_str())
            .map(str::to_owned)
            .collect())
    }

    pub(crate) fn invalid_response(&self, message: impl Into<String>) -> LlmError {
        LlmError::InvalidResponse {
            provider: self.provider_name.clone(),
            message: message.into(),
        }
    }
}

/// Joins a base URL and a path without doubling or dropping the `/`.
pub(crate) fn join_url(base_url: &str, path: &str) -> String {
    format!(
        "{}/{}",
        base_url.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}
