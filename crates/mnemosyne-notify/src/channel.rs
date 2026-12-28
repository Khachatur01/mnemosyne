use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::header::{AUTHORIZATION, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::NotifyError;
use crate::model::{NotifyFuture, ReminderEvent};
use crate::trigger::AttentionEvent;

const MAX_ERROR_BODY_CHARS: usize = 500;

/// One way of reaching people (log, webhook, later Telegram). A channel turns
/// a channel-agnostic [`ReminderEvent`] or [`AttentionEvent`] into its own
/// message.
pub trait DeliveryChannel: Send + Sync {
    fn name(&self) -> &str;

    fn deliver<'a>(&'a self, event: &'a ReminderEvent) -> NotifyFuture<'a, ()>;

    fn deliver_attention<'a>(&'a self, event: &'a AttentionEvent) -> NotifyFuture<'a, ()> {
        Box::pin(async move {
            let compat = event.to_compat_reminder_event();
            self.deliver(&compat).await
        })
    }
}

/// Writes each reminder as one line to standard error (the service journal).
pub struct LogChannel {
    name: String,
}

impl LogChannel {
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into() }
    }
}

impl DeliveryChannel for LogChannel {
    fn name(&self) -> &str {
        &self.name
    }

    fn deliver<'a>(&'a self, event: &'a ReminderEvent) -> NotifyFuture<'a, ()> {
        Box::pin(async move {
            eprintln!("reminder: {message}", message = event.message());
            Ok(())
        })
    }

    fn deliver_attention<'a>(&'a self, event: &'a AttentionEvent) -> NotifyFuture<'a, ()> {
        Box::pin(async move {
            eprintln!("attention: {message}", message = event.message());
            Ok(())
        })
    }
}

/// POSTs `{"event": ..., "message": ...}` as JSON to a fixed URL, for ntfy,
/// Home Assistant, n8n and similar bridges. Any non-2xx answer is a failure
/// and is retried on later scheduler ticks.
pub struct WebhookChannel {
    name: String,
    url: String,
    bearer_token: Option<String>,
    client: reqwest::Client,
}

impl WebhookChannel {
    pub fn new(
        name: impl Into<String>,
        url: impl Into<String>,
        bearer_token: Option<String>,
        timeout: Duration,
    ) -> Result<Self, NotifyError> {
        let name = name.into();
        let url = url.into();
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return Err(NotifyError::Config(format!(
                "webhook channel `{name}` needs an http(s) URL"
            )));
        }
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .map_err(|error| NotifyError::Config(format!("HTTP client: {error}")))?;
        Ok(Self {
            name,
            url,
            bearer_token,
            client,
        })
    }

    fn failure(&self, message: String) -> NotifyError {
        NotifyError::Delivery {
            channel: self.name.clone(),
            message,
        }
    }
}

impl WebhookChannel {
    async fn post_payload<T: serde::Serialize + Sync>(
        &self,
        payload: &T,
    ) -> Result<(), NotifyError> {
        let mut request = self.client.post(&self.url).json(payload);
        if let Some(token) = &self.bearer_token {
            let header = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| self.failure("bearer token is not a valid header".to_owned()))?;
            request = request.header(AUTHORIZATION, header);
        }
        let response = request
            .send()
            .await
            .map_err(|error| self.failure(error.to_string()))?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        let body = response.text().await.unwrap_or_default();
        let body: String = body.chars().take(MAX_ERROR_BODY_CHARS).collect();
        Err(self.failure(format!("HTTP {status}: {body}")))
    }
}

impl DeliveryChannel for WebhookChannel {
    fn name(&self) -> &str {
        &self.name
    }

    fn deliver<'a>(&'a self, event: &'a ReminderEvent) -> NotifyFuture<'a, ()> {
        Box::pin(async move {
            self.post_payload(&json!({
                "event": event,
                "message": event.message(),
            }))
            .await
        })
    }

    fn deliver_attention<'a>(&'a self, event: &'a AttentionEvent) -> NotifyFuture<'a, ()> {
        Box::pin(async move {
            self.post_payload(&json!({
                "event": event,
                "message": event.message(),
            }))
            .await
        })
    }
}

/// Keeps every delivered event in memory; can be told to fail. For tests.
pub struct RecordingChannel {
    name: String,
    delivered: Mutex<Vec<ReminderEvent>>,
    attention_delivered: Mutex<Vec<AttentionEvent>>,
    failures_left: Mutex<u32>,
}

impl RecordingChannel {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            delivered: Mutex::new(Vec::new()),
            attention_delivered: Mutex::new(Vec::new()),
            failures_left: Mutex::new(0),
        }
    }

    /// Makes the next `count` deliveries fail.
    pub fn fail_next(&self, count: u32) {
        *self.failures_left.lock().expect("failures lock poisoned") = count;
    }

    pub fn delivered(&self) -> Vec<ReminderEvent> {
        self.delivered
            .lock()
            .expect("delivered lock poisoned")
            .clone()
    }

    pub fn attention_delivered(&self) -> Vec<AttentionEvent> {
        self.attention_delivered
            .lock()
            .expect("attention_delivered lock poisoned")
            .clone()
    }
}

impl DeliveryChannel for RecordingChannel {
    fn name(&self) -> &str {
        &self.name
    }

    fn deliver<'a>(&'a self, event: &'a ReminderEvent) -> NotifyFuture<'a, ()> {
        Box::pin(async move {
            {
                let mut failures_left = self.failures_left.lock().expect("failures lock poisoned");
                if *failures_left > 0 {
                    *failures_left -= 1;
                    return Err(NotifyError::Delivery {
                        channel: self.name.clone(),
                        message: "scripted failure".to_owned(),
                    });
                }
            }
            self.delivered
                .lock()
                .expect("delivered lock poisoned")
                .push(event.clone());
            Ok(())
        })
    }

    fn deliver_attention<'a>(&'a self, event: &'a AttentionEvent) -> NotifyFuture<'a, ()> {
        Box::pin(async move {
            {
                let mut failures_left = self.failures_left.lock().expect("failures lock poisoned");
                if *failures_left > 0 {
                    *failures_left -= 1;
                    return Err(NotifyError::Delivery {
                        channel: self.name.clone(),
                        message: "scripted failure".to_owned(),
                    });
                }
            }
            self.attention_delivered
                .lock()
                .expect("attention_delivered lock poisoned")
                .push(event.clone());
            Ok(())
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChannelKind {
    Log,
    Webhook,
}

fn default_webhook_timeout_seconds() -> u64 {
    10
}

/// `[[notify.channels]]`: a named delivery channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelConfig {
    pub name: String,
    pub kind: ChannelKind,
    /// Webhook target URL.
    #[serde(default)]
    pub url: Option<String>,
    /// Environment variable holding a bearer token for the webhook.
    #[serde(default)]
    pub bearer_token_env: Option<String>,
    /// File holding a bearer token for the webhook (sops-nix / agenix).
    #[serde(default)]
    pub bearer_token_file: Option<PathBuf>,
    /// Bearer token from the secret store; set at runtime, never serialized.
    #[serde(skip)]
    pub bearer_token: Option<String>,
    #[serde(default = "default_webhook_timeout_seconds")]
    pub timeout_seconds: u64,
}

impl ChannelConfig {
    pub fn build(&self) -> Result<Arc<dyn DeliveryChannel>, NotifyError> {
        match self.kind {
            ChannelKind::Log => Ok(Arc::new(LogChannel::new(&self.name))),
            ChannelKind::Webhook => {
                let url = self.url.as_deref().ok_or_else(|| {
                    NotifyError::Config(format!("webhook channel `{}` needs `url`", self.name))
                })?;
                Ok(Arc::new(WebhookChannel::new(
                    &self.name,
                    url,
                    self.resolve_bearer_token()?,
                    Duration::from_secs(self.timeout_seconds.max(1)),
                )?))
            }
        }
    }

    fn resolve_bearer_token(&self) -> Result<Option<String>, NotifyError> {
        if let Some(token) = &self.bearer_token {
            return Ok(Some(token.clone()));
        }
        match (&self.bearer_token_env, &self.bearer_token_file) {
            (Some(_), Some(_)) => Err(NotifyError::Config(format!(
                "channel `{}`: set `bearer_token_env` or `bearer_token_file`, not both",
                self.name
            ))),
            (Some(variable), None) => std::env::var(variable).map(Some).map_err(|_| {
                NotifyError::Config(format!(
                    "channel `{}`: environment variable `{variable}` is not set",
                    self.name
                ))
            }),
            (None, Some(path)) => std::fs::read_to_string(path)
                .map(|token| Some(token.trim().to_owned()))
                .map_err(|error| {
                    NotifyError::Config(format!(
                        "channel `{}`: cannot read `{}`: {error}",
                        self.name,
                        path.display()
                    ))
                }),
            (None, None) => Ok(None),
        }
    }
}

/// Builds every configured channel, refusing duplicate names.
pub fn build_channels(
    configs: &[ChannelConfig],
) -> Result<BTreeMap<String, Arc<dyn DeliveryChannel>>, NotifyError> {
    let mut channels = BTreeMap::new();
    for config in configs {
        let name = config.name.as_str();
        if name.trim().is_empty() || name.trim() != name {
            return Err(NotifyError::Config(format!(
                "channel name `{name}` must be non-empty without surrounding spaces"
            )));
        }
        if channels.insert(name.to_owned(), config.build()?).is_some() {
            return Err(NotifyError::Config(format!("duplicate channel `{name}`")));
        }
    }
    Ok(channels)
}
