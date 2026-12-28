//! The bot's own API and page: its Telegram token, pairing chats, the
//! conversation settings, and pointing the service's attention events here. It
//! answers to the Mnemosyne owner token, checked against the service; the
//! first sign-in also gives the bot that token to reach the service with,
//! and signing in with a new one (after the owner token was replaced)
//! updates it.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use mnemosyne_cli::{CliError, CliNotificationPreferenceUpdate, MnemosyneRestClient};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::TelegramError;
use mnemosyne_llm::{ChatRequest, ModelTarget};

use crate::bot::{Bot, SetTokenError};
use crate::model::{ModelError, ModelView, ProviderRequest};
use crate::state::{ChatSettings, StateError};

const INDEX_HTML: &str = include_str!("../assets/index.html");
const BOT_JS: &str = include_str!("../assets/bot.js");
const STYLE_CSS: &str = include_str!("../assets/style.css");
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self'; \
img-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";
/// The service's webhook channel that brings attention events here.
const CHANNEL_NAME: &str = "telegram";

struct Manage {
    bot: Arc<Bot>,
    push_url: String,
}

/// The page at `/`, the API under `/api/v1/`.
pub fn manage_router(bot: Arc<Bot>, push_url: String) -> Router {
    Router::new()
        .route("/", get(|| page(INDEX_HTML, "text/html; charset=utf-8")))
        .route(
            "/assets/bot.js",
            get(|| page(BOT_JS, "text/javascript; charset=utf-8")),
        )
        .route(
            "/assets/style.css",
            get(|| page(STYLE_CSS, "text/css; charset=utf-8")),
        )
        .route("/api/v1/status", get(status))
        .route(
            "/api/v1/telegram/token",
            put(set_telegram_token).delete(clear_telegram_token),
        )
        .route("/api/v1/chats", get(chats))
        .route("/api/v1/chats/{chat_id}", delete(unlink_chat))
        .route("/api/v1/pairing-codes", post(new_pairing_code))
        .route("/api/v1/settings", get(settings).put(set_settings))
        .route("/api/v1/attention/connect", post(connect_attention))
        .route("/api/v1/model", get(model))
        .route(
            "/api/v1/model/providers/{name}",
            put(put_provider).delete(remove_provider),
        )
        .route(
            "/api/v1/model/providers/{name}/models",
            get(provider_models),
        )
        .route("/api/v1/model/routes", put(set_routes))
        .route("/api/v1/model/test", post(test_model))
        .route(
            "/api/v1/instructions",
            get(instructions).put(set_instructions),
        )
        .with_state(Arc::new(Manage { bot, push_url }))
}

async fn page(body: &'static str, content_type: &'static str) -> Response {
    let mut response = body.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CONTENT_SECURITY_POLICY),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// An answer of the API that is not a success: `{"error": "..."}`.
#[derive(Debug)]
struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<ModelError> for ApiError {
    fn from(error: ModelError) -> Self {
        match error {
            ModelError::Invalid(reason) => Self(StatusCode::BAD_REQUEST, reason),
            ModelError::InUse(reason) => Self(StatusCode::CONFLICT, reason),
            ModelError::Unknown(reason) => Self(StatusCode::NOT_FOUND, reason),
            ModelError::State(error) => error.into(),
        }
    }
}

impl From<StateError> for ApiError {
    fn from(error: StateError) -> Self {
        match error {
            StateError::Invalid(reason) => Self(StatusCode::BAD_REQUEST, reason),
            other => Self(StatusCode::INTERNAL_SERVER_ERROR, other.to_string()),
        }
    }
}

/// What the service said, passed on as a failure of the service.
fn service_error(error: &CliError) -> ApiError {
    let message = match error {
        CliError::HttpStatus { message, .. } => format!("Mnemosyne said: {message}"),
        CliError::Transport(_) => "Mnemosyne cannot be reached".to_owned(),
        other => other.to_string(),
    };
    ApiError(StatusCode::BAD_GATEWAY, message)
}

/// Lets in the owner token. One the bot does not hold yet is checked with
/// the service and, when it is accepted, kept as the bot's own.
async fn authorize(manage: &Manage, headers: &HeaderMap) -> Result<(), ApiError> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| {
            ApiError(
                StatusCode::UNAUTHORIZED,
                "sign in with the Mnemosyne owner token".to_owned(),
            )
        })?;
    let state = manage.bot.state();
    if state.is_server_token(token) {
        return Ok(());
    }
    let client = MnemosyneRestClient::new(manage.bot.server_url(), token)
        .map_err(|error| ApiError(StatusCode::BAD_REQUEST, error.to_string()))?;
    match client.session().await {
        Ok(_) => {
            state.set_server_token(token)?;
            Ok(())
        }
        Err(error) if error.http_status() == Some(401) => Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "Mnemosyne does not accept that token".to_owned(),
        )),
        Err(error) => Err(service_error(&error)),
    }
}

#[derive(Serialize)]
struct StatusView {
    server: ServerStatus,
    telegram: TelegramStatus,
    linked_chats: usize,
    attention: AttentionStatus,
    assistant: AssistantStatus,
}

#[derive(Serialize)]
struct AssistantStatus {
    /// `own` (the bot's model) or `server` (the service's assistant).
    uses: &'static str,
    model: Option<String>,
}

#[derive(Serialize)]
struct ServerStatus {
    url: String,
    connected: bool,
    error: Option<String>,
}

#[derive(Serialize)]
struct TelegramStatus {
    token_set: bool,
    bot_username: Option<String>,
    error: Option<String>,
}

#[derive(Serialize)]
struct AttentionStatus {
    push_url: String,
}

async fn status_view(manage: &Manage) -> Result<StatusView, ApiError> {
    let bot = &manage.bot;
    let server_error = match bot.client() {
        Ok(client) => client.session().await.err().map(|error| match error {
            CliError::HttpStatus { status: 401, .. } => {
                "Mnemosyne no longer accepts the bot's token; sign in again".to_owned()
            }
            other => service_error(&other).1,
        }),
        Err(error) => Some(error.to_string()),
    };
    Ok(StatusView {
        server: ServerStatus {
            url: bot.server_url().to_owned(),
            connected: server_error.is_none(),
            error: server_error,
        },
        telegram: TelegramStatus {
            token_set: bot.state().telegram_token()?.is_some(),
            bot_username: bot.state().bot_username(),
            error: bot.last_poll_error(),
        },
        linked_chats: bot.state().linked_chats().len(),
        attention: AttentionStatus {
            push_url: manage.push_url.clone(),
        },
        assistant: match bot.own_model() {
            Some(model) => AssistantStatus {
                uses: "own",
                model: Some(model.describe()),
            },
            None => AssistantStatus {
                uses: "server",
                model: None,
            },
        },
    })
}

async fn status(
    State(manage): State<Arc<Manage>>,
    headers: HeaderMap,
) -> Result<Json<StatusView>, ApiError> {
    authorize(&manage, &headers).await?;
    Ok(Json(status_view(&manage).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenRequest {
    token: String,
}

async fn set_telegram_token(
    State(manage): State<Arc<Manage>>,
    headers: HeaderMap,
    Json(request): Json<TokenRequest>,
) -> Result<Json<StatusView>, ApiError> {
    authorize(&manage, &headers).await?;
    let token = request.token.trim();
    if token.is_empty() || token.contains(char::is_whitespace) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "paste the token @BotFather gave, like 123456:ABC-DEF…".to_owned(),
        ));
    }
    match manage.bot.set_telegram_token(token).await {
        Ok(_) => Ok(Json(status_view(&manage).await?)),
        Err(SetTokenError::Telegram(TelegramError::Api(reason))) => Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("Telegram refused the token: {reason}"),
        )),
        Err(SetTokenError::Telegram(error)) => {
            Err(ApiError(StatusCode::BAD_GATEWAY, error.to_string()))
        }
        Err(SetTokenError::State(error)) => Err(error.into()),
    }
}

async fn clear_telegram_token(
    State(manage): State<Arc<Manage>>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    authorize(&manage, &headers).await?;
    manage.bot.clear_telegram_token()?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
struct ChatView {
    chat_id: i64,
    label: Option<String>,
    linked_at: Option<DateTime<Utc>>,
}

async fn chats(
    State(manage): State<Arc<Manage>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    authorize(&manage, &headers).await?;
    let chats: Vec<ChatView> = manage
        .bot
        .state()
        .linked_chats()
        .into_iter()
        .map(|(chat_id, chat)| ChatView {
            chat_id,
            label: chat.label,
            linked_at: chat.linked_at,
        })
        .collect();
    Ok(Json(json!({ "chats": chats })))
}

async fn unlink_chat(
    State(manage): State<Arc<Manage>>,
    headers: HeaderMap,
    Path(chat_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    authorize(&manage, &headers).await?;
    match manage.bot.state().unlink(chat_id)? {
        Some(_) => Ok(StatusCode::NO_CONTENT),
        None => Err(ApiError(
            StatusCode::NOT_FOUND,
            format!("chat {chat_id} is not linked"),
        )),
    }
}

async fn new_pairing_code(
    State(manage): State<Arc<Manage>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    authorize(&manage, &headers).await?;
    let state = manage.bot.state();
    let (code, expires_at) = state.new_pairing_code()?;
    Ok(Json(json!({
        "code": code,
        "expires_at": expires_at,
        "bot_username": state.bot_username(),
    })))
}

async fn settings(
    State(manage): State<Arc<Manage>>,
    headers: HeaderMap,
) -> Result<Json<ChatSettings>, ApiError> {
    authorize(&manage, &headers).await?;
    Ok(Json(manage.bot.state().settings()))
}

async fn set_settings(
    State(manage): State<Arc<Manage>>,
    headers: HeaderMap,
    Json(settings): Json<ChatSettings>,
) -> Result<Json<ChatSettings>, ApiError> {
    authorize(&manage, &headers).await?;
    manage.bot.state().set_settings(settings)?;
    Ok(Json(settings))
}

/// Has the service send attention events here: a webhook channel named
/// `telegram` with the bot's push secret, among the notification channels.
async fn connect_attention(
    State(manage): State<Arc<Manage>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    authorize(&manage, &headers).await?;
    let client = manage
        .bot
        .client()
        .map_err(|error| ApiError(StatusCode::CONFLICT, error.to_string()))?;
    let secret = manage.bot.state().push_secret()?;
    client
        .administer(&json!({
            "action": "put_channel",
            "name": CHANNEL_NAME,
            "kind": "webhook",
            "url": manage.push_url,
            "bearer_token": { "set": secret },
        }))
        .await
        .map_err(|error| service_error(&error))?;
    let current = client
        .notification_preferences()
        .await
        .map_err(|error| service_error(&error))?;
    let mut channels = current.preference.channels;
    if !channels.iter().any(|channel| channel == CHANNEL_NAME) {
        channels.push(CHANNEL_NAME.to_owned());
        client
            .update_notification_preferences(&CliNotificationPreferenceUpdate {
                channels: Some(channels),
                ..Default::default()
            })
            .await
            .map_err(|error| service_error(&error))?;
    }
    Ok(Json(
        json!({ "channel": CHANNEL_NAME, "push_url": manage.push_url }),
    ))
}

async fn model(
    State(manage): State<Arc<Manage>>,
    headers: HeaderMap,
) -> Result<Json<ModelView>, ApiError> {
    authorize(&manage, &headers).await?;
    Ok(Json(crate::model::view(manage.bot.state())))
}

async fn put_provider(
    State(manage): State<Arc<Manage>>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(request): Json<ProviderRequest>,
) -> Result<Json<ModelView>, ApiError> {
    authorize(&manage, &headers).await?;
    crate::model::put_provider(manage.bot.state(), &name, request)?;
    manage.bot.reload_model()?;
    Ok(Json(crate::model::view(manage.bot.state())))
}

async fn remove_provider(
    State(manage): State<Arc<Manage>>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    authorize(&manage, &headers).await?;
    crate::model::remove_provider(manage.bot.state(), &name)?;
    manage.bot.reload_model()?;
    Ok(StatusCode::NO_CONTENT)
}

async fn provider_models(
    State(manage): State<Arc<Manage>>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    authorize(&manage, &headers).await?;
    let state = manage.bot.state();
    let provider = state
        .model_providers()
        .remove(&name)
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no provider `{name}`")))?;
    let config = crate::model::provider_config(state, &provider)?;
    let models = config
        .adapter
        .adapter()
        .list_models(&name, &config)
        .await
        .map_err(|error| ApiError(StatusCode::BAD_GATEWAY, error.to_string()))?;
    Ok(Json(json!({ "models": models })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoutesRequest {
    routes: Vec<ModelTarget>,
}

async fn set_routes(
    State(manage): State<Arc<Manage>>,
    headers: HeaderMap,
    Json(request): Json<RoutesRequest>,
) -> Result<Json<ModelView>, ApiError> {
    authorize(&manage, &headers).await?;
    crate::model::set_routes(manage.bot.state(), request.routes)?;
    manage.bot.reload_model()?;
    Ok(Json(crate::model::view(manage.bot.state())))
}

/// Asks the bot's model for a one-word answer.
async fn test_model(
    State(manage): State<Arc<Manage>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    authorize(&manage, &headers).await?;
    let model = manage.bot.own_model().ok_or_else(|| {
        ApiError(
            StatusCode::CONFLICT,
            "the bot has no model of its own; it uses the server's assistant".to_owned(),
        )
    })?;
    let answer = model
        .complete(&ChatRequest {
            system: "You check that a connection works.".to_owned(),
            user: "Reply with the single word OK.".to_owned(),
            json_schema: None,
            max_tokens: Some(64),
        })
        .await
        .map_err(|error| ApiError(StatusCode::BAD_GATEWAY, error.to_string()))?;
    Ok(Json(json!({
        "reply": answer.text.trim(),
        "model": format!("{}/{}", answer.provider, answer.model),
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstructionsRequest {
    instructions: Option<String>,
}

/// The bot's instructions, the service's assistant instructions it uses
/// when it has none, and the built-in prompt both are added to.
async fn instructions(
    State(manage): State<Arc<Manage>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    authorize(&manage, &headers).await?;
    let overview = match manage.bot.client() {
        Ok(client) => client.admin_overview().await.ok(),
        Err(_) => None,
    };
    let pick = |path: &[&str]| {
        let mut value = overview.as_ref()?;
        for key in path {
            value = value.get(*key)?;
        }
        value.as_str().map(str::to_owned)
    };
    Ok(Json(json!({
        "instructions": manage.bot.state().instructions(),
        "server_instructions": pick(&["settings", "instructions", "assistant"]),
        "builtin_prompt": pick(&["catalog", "builtin_prompts", "assistant"]),
        "max_chars": crate::state::MAX_INSTRUCTION_CHARS,
    })))
}

async fn set_instructions(
    State(manage): State<Arc<Manage>>,
    headers: HeaderMap,
    Json(request): Json<InstructionsRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    authorize(&manage, &headers).await?;
    manage
        .bot
        .state()
        .set_instructions(request.instructions.as_deref())?;
    instructions(State(manage), headers).await
}
