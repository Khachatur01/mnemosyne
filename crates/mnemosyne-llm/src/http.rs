use std::time::Duration;

use reqwest::header::{HeaderMap, RETRY_AFTER};
use serde_json::Value;

use crate::error::LlmError;

const INITIAL_BACKOFF: Duration = Duration::from_millis(500);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
const MAX_ERROR_BODY_CHARS: usize = 2000;

/// JSON-over-HTTP transport shared by the providers: one client per provider,
/// bounded retries with exponential backoff for transient failures.
pub(crate) struct JsonTransport {
    pub(crate) provider_name: String,
    client: reqwest::Client,
    max_retries: u32,
}

impl JsonTransport {
    pub(crate) fn new(
        provider_name: &str,
        timeout_seconds: u64,
        max_retries: u32,
    ) -> Result<Self, LlmError> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(timeout_seconds.max(1)))
            .build()
            .map_err(|error| LlmError::Config(format!("HTTP client: {error}")))?;
        Ok(Self {
            provider_name: provider_name.to_owned(),
            client,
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

    async fn post_once(
        &self,
        url: &str,
        headers: &HeaderMap,
        body: &Value,
    ) -> (Result<Value, LlmError>, Option<Duration>) {
        let response = match self
            .client
            .post(url)
            .headers(headers.clone())
            .json(body)
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => return (Err(self.transport_error(error)), None),
        };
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
        LlmError::Transport {
            provider: self.provider_name.clone(),
            message: error.to_string(),
        }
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
