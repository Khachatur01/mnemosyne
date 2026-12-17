//! The Bot API wire format, against a loopback server that speaks it.

use std::sync::{Arc, Mutex};

use axum::extract::{Path, State};
use axum::routing::post;
use axum::{Json, Router};
use mnemosyne_telegram::api::{Button, HttpTelegram, TelegramApi, TelegramError};
use serde_json::{Value, json};
use tokio::net::TcpListener;

type Calls = Arc<Mutex<Vec<(String, Value)>>>;

async fn bot_api(
    State(calls): State<Calls>,
    Path((token, method)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Json<Value> {
    assert_eq!(token, "bot123:secret");
    calls.lock().unwrap().push((method.clone(), body));
    Json(match method.as_str() {
        "getUpdates" => json!({
            "ok": true,
            "result": [
                { "update_id": 5, "message": {
                    "message_id": 9, "date": 1, "from": { "id": 1 },
                    "chat": { "id": 77, "type": "private" }, "text": "hello" } },
                { "update_id": 6, "callback_query": {
                    "id": "cb", "data": "a:abc",
                    "message": { "message_id": 9, "chat": { "id": 77, "type": "private" } } } },
                { "update_id": 7, "edited_message": { "message_id": 1 } },
            ],
        }),
        "sendMessage" => json!({ "ok": true, "result": { "message_id": 10 } }),
        "answerCallbackQuery" => json!({ "ok": true, "result": true }),
        _ => json!({ "ok": false, "description": "Bad Request: no such method" }),
    })
}

#[tokio::test]
async fn requests_and_replies_follow_the_bot_api() {
    let calls: Calls = Calls::default();
    let app = Router::new()
        .route("/{token}/{method}", post(bot_api))
        .with_state(calls.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let telegram = HttpTelegram::new(&format!("http://{address}/"), "123:secret").unwrap();

    let updates = telegram.get_updates(5, 0).await.unwrap();
    assert_eq!(updates.len(), 3);
    assert_eq!(updates[0].message.as_ref().unwrap().chat.id, 77);
    assert_eq!(
        updates[0].message.as_ref().unwrap().text.as_deref(),
        Some("hello")
    );
    assert_eq!(
        updates[1].callback_query.as_ref().unwrap().data.as_deref(),
        Some("a:abc")
    );
    assert!(updates[2].message.is_none() && updates[2].callback_query.is_none());

    telegram
        .send_message(
            77,
            "Pick",
            &[Button {
                label: "Done".to_owned(),
                data: "a:1".to_owned(),
            }],
        )
        .await
        .unwrap();
    telegram.send_message(77, "Plain", &[]).await.unwrap();
    telegram.answer_callback("cb", "ok").await.unwrap();

    let calls = calls.lock().unwrap();
    assert_eq!(calls[0].0, "getUpdates");
    assert_eq!(calls[0].1["offset"], 5);
    assert_eq!(
        calls[0].1["allowed_updates"],
        json!(["message", "callback_query"])
    );
    assert_eq!(
        calls[1].1["reply_markup"]["inline_keyboard"],
        json!([[{ "text": "Done", "callback_data": "a:1" }]])
    );
    assert!(calls[2].1.get("reply_markup").is_none());
    assert_eq!(calls[3].1["callback_query_id"], "cb");
}

#[tokio::test]
async fn transport_errors_never_contain_the_token() {
    let unreachable = HttpTelegram::new("http://127.0.0.1:1", "999:topsecret").unwrap();
    let error = unreachable.send_message(1, "hi", &[]).await.unwrap_err();
    assert!(matches!(error, TelegramError::Transport(_)));
    assert!(!error.to_string().contains("topsecret"), "{error}");
}

#[tokio::test]
async fn voice_messages_are_downloaded_by_their_file_path() {
    use axum::routing::get;
    let app = Router::new()
        .route(
            "/bot123:secret/getFile",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(body["file_id"], "voice-1");
                Json(json!({ "ok": true, "result": {
                    "file_id": "voice-1", "file_path": "voice/file_3.oga" } }))
            }),
        )
        .route(
            "/file/bot123:secret/voice/file_3.oga",
            get(|| async { b"OggS voice".to_vec() }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let telegram = HttpTelegram::new(&format!("http://{address}"), "123:secret").unwrap();
    assert_eq!(
        telegram.download_file("voice-1").await.unwrap(),
        b"OggS voice"
    );

    // A voice message reads with its file.
    let update: mnemosyne_telegram::api::Update = serde_json::from_value(json!({
        "update_id": 1,
        "message": { "message_id": 3, "chat": { "id": 77, "type": "private" },
            "voice": { "file_id": "voice-1", "file_unique_id": "u", "duration": 4,
                "mime_type": "audio/ogg", "file_size": 10 } }
    }))
    .unwrap();
    let voice = update.message.unwrap().voice.unwrap();
    assert_eq!(voice.file_id, "voice-1");
    assert_eq!(voice.file_size, Some(10));
}
