//! Provider wire formats against loopback fake servers; no network needed.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use mnemosyne_llm::{ChatRequest, LlmConfig, LlmError, LlmTask, ModelRouter};
use serde_json::{Value, json};
use tokio::net::TcpListener;

#[derive(Default)]
struct FakeServer {
    replies: Mutex<VecDeque<(u16, Value)>>,
    requests: Mutex<Vec<(String, HeaderMap, Value)>>,
}

async fn record(
    State(server): State<Arc<FakeServer>>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: axum::Json<Value>,
) -> impl IntoResponse {
    server
        .requests
        .lock()
        .unwrap()
        .push((uri.path().to_owned(), headers, body.0));
    let (status, reply) = server
        .replies
        .lock()
        .unwrap()
        .pop_front()
        .expect("unexpected request");
    (StatusCode::from_u16(status).unwrap(), axum::Json(reply))
}

async fn start(replies: Vec<(u16, Value)>) -> (String, Arc<FakeServer>) {
    let server = Arc::new(FakeServer {
        replies: Mutex::new(replies.into()),
        requests: Mutex::default(),
    });
    let router = Router::new()
        .route("/{*path}", post(record))
        .with_state(server.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (format!("http://{address}"), server)
}

fn config(toml_text: &str) -> LlmConfig {
    toml::from_str(toml_text).unwrap()
}

fn extraction_request() -> ChatRequest {
    ChatRequest {
        system: "system prompt".to_owned(),
        user: "user text".to_owned(),
        json_schema: Some(json!({ "type": "object" })),
        max_tokens: None,
    }
}

#[tokio::test]
async fn anthropic_sends_messages_api_shape_and_retries_overload() {
    let (base_url, server) = start(vec![
        (
            529,
            json!({ "type": "error", "error": { "type": "overloaded_error" } }),
        ),
        (
            200,
            json!({
                "model": "claude-opus-5-5",
                "stop_reason": "end_turn",
                "content": [
                    { "type": "thinking", "thinking": "" },
                    { "type": "text", "text": "{\"items\": []}" }
                ]
            }),
        ),
    ])
    .await;
    // SAFETY: tests in this binary do not read this variable concurrently.
    unsafe { std::env::set_var("MNEMOSYNE_TEST_ANTHROPIC_KEY", "sk-test") };
    let router = ModelRouter::from_config(&config(&format!(
        r#"
[providers.claude]
adapter = "anthropic"
base_url = "{base_url}"
api_key_env = "MNEMOSYNE_TEST_ANTHROPIC_KEY"
max_retries = 1

[tasks.chat]
provider = "claude"
model = "claude-opus-5-5"
effort = "medium"
"#
    )))
    .unwrap();

    let model = router.chat_model(false).unwrap();
    assert_eq!(model.describe(), "claude/claude-opus-5-5");
    let response = model.complete(&extraction_request()).await.unwrap();
    assert_eq!(response.text, "{\"items\": []}");

    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "one retry after the 529");
    let (path, headers, body) = &requests[1];
    assert_eq!(path, "/v1/messages");
    assert_eq!(headers["x-api-key"], "sk-test");
    assert_eq!(headers["anthropic-version"], "2026-10-21");
    assert_eq!(headers["anthropic-beta"], "server-side-fallback-2026-07-01");
    assert_eq!(body["model"], "claude-opus-5-5");
    assert_eq!(body["system"], "system prompt");
    assert_eq!(body["messages"][0]["content"], "user text");
    assert_eq!(body["output_config"]["format"]["type"], "json_schema");
    assert_eq!(body["output_config"]["effort"], "medium");
    assert_eq!(body["fallbacks"], "default");
    assert!(body.get("thinking").is_none());
}

#[tokio::test]
async fn anthropic_refusal_and_truncation_are_errors() {
    let (base_url, _server) = start(vec![
        (200, json!({ "stop_reason": "refusal", "content": [] })),
        (
            200,
            json!({ "stop_reason": "max_tokens", "content": [{ "type": "text", "text": "{" }] }),
        ),
    ])
    .await;
    let key_file = std::env::temp_dir().join(format!("mnemosyne-llm-key-{}", std::process::id()));
    std::fs::write(&key_file, "sk-file\n").unwrap();
    let router = ModelRouter::from_config(&config(&format!(
        r#"
[providers.claude]
kind = "anthropic"
base_url = "{base_url}"
api_key_file = "{}"
options = {{ server_fallbacks = false }}

[tasks.chat]
provider = "claude"
model = "claude-haiku-5-5"
"#,
        key_file.display()
    )))
    .unwrap();
    let model = router.chat_model(false).unwrap();
    assert!(matches!(
        model.complete(&extraction_request()).await,
        Err(LlmError::Refusal { .. })
    ));
    assert!(matches!(
        model.complete(&extraction_request()).await,
        Err(LlmError::Truncated { .. })
    ));
    std::fs::remove_file(key_file).unwrap();
}

#[tokio::test]
async fn openai_compatible_chat_and_embeddings() {
    let (base_url, server) = start(vec![
        (
            200,
            json!({
                "model": "qwen3",
                "choices": [{ "finish_reason": "stop", "message": { "content": "{\"items\": []}" } }]
            }),
        ),
        (
            200,
            json!({ "data": [
                { "index": 1, "embedding": [0.0, 1.0] },
                { "index": 0, "embedding": [1.0, 0.0] }
            ] }),
        ),
        (400, json!({ "error": "bad model" })),
    ])
    .await;
    let router = ModelRouter::from_config(&config(&format!(
        r#"
[providers.ollama]
adapter = "openai-compatible"
base_url = "{base_url}/v1/"
max_retries = 3

[tasks.private_chat]
provider = "ollama"
model = "qwen3"

[tasks.embed]
provider = "ollama"
model = "nomic-embed-text"
"#
    )))
    .unwrap();

    let chat = router.chat_model(true).unwrap();
    assert_eq!(
        chat.complete(&extraction_request()).await.unwrap().model,
        "qwen3"
    );
    assert!(matches!(
        router.chat_model(false),
        Err(LlmError::Unrouted(LlmTask::Chat))
    ));

    let embedder = router.embedder(false).unwrap();
    let vectors = embedder
        .embed_batch(&["first".to_owned(), "second".to_owned()])
        .await
        .unwrap();
    assert_eq!(vectors, vec![vec![1.0, 0.0], vec![0.0, 1.0]]);

    // A 400 is not transient: no retries even though max_retries = 3.
    assert!(matches!(
        embedder.embed_batch(&["x".to_owned()]).await,
        Err(LlmError::Status { status: 400, .. })
    ));

    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].0, "/v1/chat/completions");
    assert_eq!(requests[0].2["messages"][0]["role"], "system");
    assert_eq!(
        requests[0].2["response_format"]["json_schema"]["strict"],
        true
    );
    assert!(requests[0].1.get("authorization").is_none());
    assert_eq!(requests[1].0, "/v1/embeddings");
    assert_eq!(requests[1].2["input"], json!(["first", "second"]));
}

#[tokio::test]
async fn adapters_list_the_models_their_provider_offers() {
    type Seen = Arc<Mutex<Vec<(String, HeaderMap)>>>;
    async fn listing(
        State(seen): State<Seen>,
        uri: axum::http::Uri,
        headers: HeaderMap,
    ) -> axum::Json<Value> {
        seen.lock().unwrap().push((uri.to_string(), headers));
        axum::Json(json!({ "data": [{ "id": "zeta" }, { "id": "alpha-embed" }] }))
    }
    let seen: Seen = Arc::default();
    let router = Router::new()
        .route("/{*path}", axum::routing::get(listing))
        .with_state(seen.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let mut llm = config(&format!(
        r#"
[providers.local]
adapter = "openai-compatible"
base_url = "http://{address}/v1"

[providers.cloud]
adapter = "anthropic"
base_url = "http://{address}"
"#
    ));
    llm.providers.get_mut("cloud").unwrap().api_key = Some("secret-key".to_owned());
    let list = |name: &str| {
        let provider = llm.providers[name].clone();
        let name = name.to_owned();
        async move {
            provider
                .adapter
                .adapter()
                .list_models(&name, &provider)
                .await
                .unwrap()
        }
    };

    assert_eq!(list("local").await, ["alpha-embed", "zeta"], "sorted");
    assert_eq!(list("cloud").await, ["zeta", "alpha-embed"], "API order");

    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].0, "/v1/models");
    assert_eq!(seen[1].0, "/v1/models?limit=1000");
    assert_eq!(seen[1].1["x-api-key"], "secret-key");
}

#[tokio::test]
async fn a_slow_server_times_out_once_without_retries() {
    let calls = Arc::new(Mutex::new(0u32));
    let counted = calls.clone();
    let router = Router::new().route(
        "/{*path}",
        post(move || {
            let counted = counted.clone();
            async move {
                *counted.lock().unwrap() += 1;
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                axum::Json(json!({}))
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let router = ModelRouter::from_config(&config(&format!(
        r#"
[providers.slow]
adapter = "openai-compatible"
base_url = "http://{address}/v1"
timeout_seconds = 1
max_retries = 2

[tasks.chat]
provider = "slow"
model = "local"
"#
    )))
    .unwrap();
    let error = router
        .chat_model(false)
        .unwrap()
        .complete(&extraction_request())
        .await
        .unwrap_err();
    assert!(
        matches!(error, LlmError::TimedOut { seconds: 1, .. }),
        "{error:?}"
    );
    assert!(error.to_string().contains("timeout_seconds"));
    assert_eq!(*calls.lock().unwrap(), 1, "a timeout is not retried");
}

#[tokio::test]
async fn without_a_timeout_a_slow_answer_is_awaited() {
    let router = Router::new().route(
        "/{*path}",
        post(|| async {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            axum::Json(json!({
                "model": "local",
                "choices": [{ "message": { "content": "{\"items\": []}" }, "finish_reason": "stop" }]
            }))
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    // Stored as `null`, as the admin API saves `no_timeout`.
    let config: LlmConfig = serde_json::from_value(json!({
        "providers": { "slow": {
            "adapter": "openai-compatible",
            "base_url": format!("http://{address}/v1"),
            "timeout_seconds": null
        } },
        "tasks": { "chat": { "provider": "slow", "model": "local" } }
    }))
    .unwrap();
    assert_eq!(config.providers["slow"].timeout_seconds, None);
    let response = ModelRouter::from_config(&config)
        .unwrap()
        .chat_model(false)
        .unwrap()
        .complete(&extraction_request())
        .await
        .unwrap();
    assert_eq!(response.text, "{\"items\": []}");
}
