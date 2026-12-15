//! Where the service's reminders arrive: a webhook channel of the service
//! points here, with the shared secret as its bearer token.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::json;
use subtle::ConstantTimeEq as _;

use crate::bot::{Bot, PushError, PushedReminder};

struct PushState {
    bot: Arc<Bot>,
    secret: String,
}

/// `POST /reminders` (bearer secret) and `GET /healthz`.
pub fn push_router(bot: Arc<Bot>, secret: String) -> Router {
    Router::new()
        .route(
            "/healthz",
            get(|| async { Json(json!({ "status": "ok" })) }),
        )
        .route("/reminders", post(receive_reminder))
        .with_state(Arc::new(PushState { bot, secret }))
}

async fn receive_reminder(
    State(state): State<Arc<PushState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let presented = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or("");
    let authorized: bool = presented.as_bytes().ct_eq(state.secret.as_bytes()).into();
    if !authorized {
        return failure(StatusCode::UNAUTHORIZED, "bad or missing bearer token");
    }
    let reminder: PushedReminder = match serde_json::from_slice(&body) {
        Ok(reminder) => reminder,
        Err(error) => {
            return failure(StatusCode::BAD_REQUEST, &format!("not a reminder: {error}"));
        }
    };
    match state.bot.send_reminder(&reminder).await {
        Ok(chats) => Json(json!({ "delivered_to": chats })).into_response(),
        // The service retries failures, so a user who links later still gets it.
        Err(error @ PushError::NotLinked(_)) => failure(StatusCode::NOT_FOUND, &error.to_string()),
        Err(error) => failure(StatusCode::BAD_GATEWAY, &error.to_string()),
    }
}

fn failure(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}
