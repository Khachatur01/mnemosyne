//! Where the service's attention events arrive: a webhook channel of the service
//! points here, with the bot's push secret as its bearer token.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;
use subtle::ConstantTimeEq as _;

use crate::bot::{Bot, PushError, PushedAttention};

/// `POST /attention` (bearer push secret) and `GET /healthz`.
pub fn push_router(bot: Arc<Bot>) -> Router {
    Router::new()
        .route(
            "/healthz",
            get(|| async { Json(json!({ "status": "ok" })) }),
        )
        .route("/attention", post(receive_attention))
        .with_state(bot)
}

async fn receive_attention(
    State(bot): State<Arc<Bot>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let Ok(secret) = bot.state().push_secret() else {
        return failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "the push secret is unreadable",
        );
    };
    let presented = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or("");
    let authorized: bool = presented.as_bytes().ct_eq(secret.as_bytes()).into();
    if !authorized {
        return failure(StatusCode::UNAUTHORIZED, "bad or missing bearer token");
    }
    let attention: PushedAttention = match serde_json::from_slice(&body) {
        Ok(attention) => attention,
        Err(error) => {
            return failure(
                StatusCode::BAD_REQUEST,
                &format!("not an attention event: {error}"),
            );
        }
    };
    match bot.send_attention(&attention).await {
        Ok(chats) => Json(json!({ "delivered_to": chats })).into_response(),
        // The service retries failures, so a chat linked later still gets it.
        Err(error @ (PushError::NotLinked | PushError::NoTelegram)) => {
            failure(StatusCode::NOT_FOUND, &error.to_string())
        }
        Err(error) => failure(StatusCode::BAD_GATEWAY, &error.to_string()),
    }
}

fn failure(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}
