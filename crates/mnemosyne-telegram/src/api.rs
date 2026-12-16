//! The part of the Telegram Bot API the bot uses, behind a trait so tests can
//! stand in for Telegram.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, thiserror::Error)]
pub enum TelegramError {
    #[error("cannot reach Telegram: {0}")]
    Transport(String),

    #[error("Telegram refused the request: {0}")]
    Api(String),
}

pub type TelegramFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, TelegramError>> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Update {
    pub update_id: i64,
    #[serde(default)]
    pub message: Option<Message>,
    #[serde(default)]
    pub callback_query: Option<CallbackQuery>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub message_id: i64,
    pub chat: Chat,
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chat {
    pub id: i64,
    /// `private`, `group`, `supergroup` or `channel`.
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallbackQuery {
    pub id: String,
    #[serde(default)]
    pub data: Option<String>,
    /// The message the pressed button was under.
    #[serde(default)]
    pub message: Option<Message>,
}

/// One inline button; `data` comes back when it is pressed (at most 64 bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Button {
    pub label: String,
    pub data: String,
}

/// Makes the Telegram client for a bot token.
pub type TelegramConnector =
    Arc<dyn Fn(&str) -> Result<Arc<dyn TelegramApi>, TelegramError> + Send + Sync>;

pub trait TelegramApi: Send + Sync {
    /// The bot's username; asking at all checks the token.
    fn get_me(&self) -> TelegramFuture<'_, Option<String>> {
        Box::pin(async { Ok(None) })
    }

    /// New updates from `offset` on, waiting up to `timeout_seconds` for one.
    fn get_updates(&self, offset: i64, timeout_seconds: u64) -> TelegramFuture<'_, Vec<Update>>;

    /// Plain text, with one row of buttons under it when `buttons` is not empty.
    fn send_message<'a>(
        &'a self,
        chat_id: i64,
        text: &'a str,
        buttons: &'a [Button],
    ) -> TelegramFuture<'a, ()>;

    /// Answers a button press, showing `text` briefly.
    fn answer_callback<'a>(&'a self, callback_id: &'a str, text: &'a str)
    -> TelegramFuture<'a, ()>;

    /// Shows "typing…" in the chat for a few seconds.
    fn send_typing(&self, _chat_id: i64) -> TelegramFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

#[derive(Debug, Deserialize)]
struct ApiReply<T> {
    ok: bool,
    result: Option<T>,
    description: Option<String>,
}

/// The real Bot API over HTTPS (or any server that speaks it).
pub struct HttpTelegram {
    client: reqwest::Client,
    /// `<api url>/bot<token>`; never logged, it holds the token.
    method_base: String,
}

impl HttpTelegram {
    pub fn new(api_url: &str, bot_token: &str) -> Result<Self, TelegramError> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(90))
            .build()
            .map_err(|error| TelegramError::Transport(error.without_url().to_string()))?;
        Ok(Self {
            client,
            method_base: format!("{}/bot{}", api_url.trim_end_matches('/'), bot_token.trim()),
        })
    }

    async fn call<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        body: serde_json::Value,
    ) -> Result<T, TelegramError> {
        let response = self
            .client
            .post(format!("{}/{method}", self.method_base))
            .json(&body)
            .send()
            .await
            .map_err(|error| TelegramError::Transport(error.without_url().to_string()))?;
        let status = response.status();
        let reply: ApiReply<T> = response.json().await.map_err(|error| {
            TelegramError::Api(format!("HTTP {status}: {}", error.without_url()))
        })?;
        match (reply.ok, reply.result) {
            (true, Some(result)) => Ok(result),
            _ => Err(TelegramError::Api(
                reply
                    .description
                    .unwrap_or_else(|| format!("HTTP {status}")),
            )),
        }
    }
}

impl TelegramApi for HttpTelegram {
    fn get_updates(&self, offset: i64, timeout_seconds: u64) -> TelegramFuture<'_, Vec<Update>> {
        Box::pin(self.call(
            "getUpdates",
            json!({
                "offset": offset,
                "timeout": timeout_seconds,
                "allowed_updates": ["message", "callback_query"],
            }),
        ))
    }

    fn send_message<'a>(
        &'a self,
        chat_id: i64,
        text: &'a str,
        buttons: &'a [Button],
    ) -> TelegramFuture<'a, ()> {
        Box::pin(async move {
            let mut body = json!({
                "chat_id": chat_id,
                "text": text,
                "disable_web_page_preview": true,
            });
            if !buttons.is_empty() {
                let row: Vec<_> = buttons
                    .iter()
                    .map(|button| json!({ "text": button.label, "callback_data": button.data }))
                    .collect();
                body["reply_markup"] = json!({ "inline_keyboard": [row] });
            }
            self.call::<serde_json::Value>("sendMessage", body)
                .await
                .map(|_| ())
        })
    }

    fn answer_callback<'a>(
        &'a self,
        callback_id: &'a str,
        text: &'a str,
    ) -> TelegramFuture<'a, ()> {
        Box::pin(async move {
            self.call::<bool>(
                "answerCallbackQuery",
                json!({ "callback_query_id": callback_id, "text": text }),
            )
            .await
            .map(|_| ())
        })
    }

    fn get_me(&self) -> TelegramFuture<'_, Option<String>> {
        Box::pin(async move {
            let me: serde_json::Value = self.call("getMe", json!({})).await?;
            Ok(me["username"].as_str().map(str::to_owned))
        })
    }

    fn send_typing(&self, chat_id: i64) -> TelegramFuture<'_, ()> {
        Box::pin(async move {
            self.call::<bool>(
                "sendChatAction",
                json!({ "chat_id": chat_id, "action": "typing" }),
            )
            .await
            .map(|_| ())
        })
    }
}
