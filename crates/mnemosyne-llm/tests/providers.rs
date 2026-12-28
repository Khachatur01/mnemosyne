//! Provider wire formats against loopback fake servers; no network needed.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use mnemosyne_llm::{
    ChatModel, ChatRequest, ConversationMessage, ConversationRequest, EmbeddingModel, LlmConfig,
    LlmError, LlmTask, ModelRouter, ToolCall, ToolResult, ToolSpec, TranscriptionModel,
};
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

[tasks.capture]
provider = "claude"
model = "claude-opus-5-5"
reasoning_effort = "medium"
"#
    )))
    .unwrap();

    let model = router.chat_for(LlmTask::Capture, false).unwrap();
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
adapter = "anthropic"
base_url = "{base_url}"
api_key_file = "{}"
options = {{ server_fallbacks = false }}

[tasks.capture]
provider = "claude"
model = "claude-haiku-5-5"
"#,
        key_file.display()
    )))
    .unwrap();
    let model = router.chat_for(LlmTask::Capture, false).unwrap();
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

[tasks.capture]
provider = "ollama"
model = "qwen3"

[tasks.embed]
provider = "ollama"
model = "nomic-embed-text"
"#
    )))
    .unwrap();

    let chat = router.chat_for(LlmTask::Capture, false).unwrap();
    assert_eq!(
        chat.complete(&extraction_request()).await.unwrap().model,
        "qwen3",
        "configured capture route uses qwen3"
    );

    let embedder = router.embed_for(false).unwrap();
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

[tasks.ask]
provider = "slow"
model = "local"
"#
    )))
    .unwrap();
    let error = router
        .chat_for(LlmTask::Ask, false)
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
        "tasks": { "ask": { "provider": "slow", "model": "local" } }
    }))
    .unwrap();
    assert_eq!(config.providers["slow"].timeout_seconds, None);
    let response = ModelRouter::from_config(&config)
        .unwrap()
        .chat_for(LlmTask::Ask, false)
        .unwrap()
        .complete(&extraction_request())
        .await
        .unwrap();
    assert_eq!(response.text, "{\"items\": []}");
}

fn conversation_so_far() -> ConversationRequest {
    ConversationRequest {
        system: "be brief".to_owned(),
        messages: vec![
            ConversationMessage::User("who is Sam?".to_owned()),
            ConversationMessage::Assistant {
                text: "Looking.".to_owned(),
                tool_calls: vec![ToolCall {
                    id: "call-1".to_owned(),
                    name: "search".to_owned(),
                    input: json!({ "query": "Sam" }),
                }],
            },
            ConversationMessage::ToolResults(vec![ToolResult {
                call_id: "call-1".to_owned(),
                content: "{\"results\":[]}".to_owned(),
                is_error: false,
            }]),
        ],
        tools: vec![ToolSpec {
            name: "search".to_owned(),
            description: "Search entries".to_owned(),
            input_schema: json!({ "type": "object", "properties": { "query": { "type": "string" } } }),
        }],
        max_tokens: None,
    }
}

#[tokio::test]
async fn both_adapters_hold_conversations_with_tools() {
    let (base_url, server) = start(vec![
        (
            200,
            json!({
                "model": "claude-opus-5-5",
                "stop_reason": "tool_use",
                "content": [
                    { "type": "text", "text": "Reading." },
                    { "type": "tool_use", "id": "toolu_2", "name": "read", "input": { "path": "people/sam.md" } }
                ]
            }),
        ),
        (
            200,
            json!({
                "model": "qwen3",
                "choices": [{ "finish_reason": "tool_calls", "message": {
                    "content": null,
                    "tool_calls": [
                        { "id": "c2", "type": "function", "function": { "name": "read", "arguments": "{\"path\":\"people/sam.md\"}" } },
                        { "type": "function", "function": { "name": "search", "arguments": "not json" } }
                    ]
                } }]
            }),
        ),
        (
            200,
            json!({
                "model": "qwen3",
                "choices": [{ "finish_reason": "stop", "message": { "content": "Sam is a colleague." } }]
            }),
        ),
    ])
    .await;
    // SAFETY: tests in this binary do not read this variable concurrently.
    unsafe { std::env::set_var("MNEMOSYNE_TEST_AGENT_KEY", "sk-test") };
    let router = ModelRouter::from_config(&config(&format!(
        r#"
[providers.claude]
adapter = "anthropic"
base_url = "{base_url}"
api_key_env = "MNEMOSYNE_TEST_AGENT_KEY"
options = {{ server_fallbacks = false }}

[providers.local]
adapter = "openai-compatible"
base_url = "{base_url}/v1"

[tasks]
agent = [{{ provider = "claude", model = "claude-opus-5-5" }}]
ask = [{{ provider = "local", model = "qwen3" }}]
"#
    )))
    .unwrap();
    let request = conversation_so_far();

    let claude = router.chat_for(LlmTask::Agent, false).unwrap();
    assert_eq!(claude.describe(), "claude/claude-opus-5-5");
    let turn = claude.converse(&request).await.unwrap();
    assert_eq!(turn.text, "Reading.");
    assert_eq!(turn.tool_calls.len(), 1);
    assert_eq!(turn.tool_calls[0].id, "toolu_2");
    assert_eq!(turn.tool_calls[0].input, json!({ "path": "people/sam.md" }));

    let local = router.chat_for(LlmTask::Ask, false).unwrap();
    let turn = local.converse(&request).await.unwrap();
    assert_eq!(turn.text, "");
    assert_eq!(turn.tool_calls[0].input, json!({ "path": "people/sam.md" }));
    assert_eq!(
        (turn.tool_calls[1].id.as_str(), &turn.tool_calls[1].input),
        ("call_1", &json!("not json")),
        "unparsable arguments reach the tool, which refuses them"
    );
    let turn = local.converse(&request).await.unwrap();
    assert!(turn.tool_calls.is_empty());
    assert_eq!(turn.text, "Sam is a colleague.");

    let requests = server.requests.lock().unwrap();
    let anthropic = &requests[0].2;
    assert_eq!(anthropic["tools"][0]["input_schema"]["type"], "object");
    assert_eq!(anthropic["messages"][1]["content"][1]["type"], "tool_use");
    assert_eq!(anthropic["messages"][1]["content"][1]["id"], "call-1");
    assert_eq!(
        anthropic["messages"][2]["content"][0],
        json!({ "type": "tool_result", "tool_use_id": "call-1", "content": "{\"results\":[]}", "is_error": false })
    );
    let openai = &requests[1].2;
    assert_eq!(openai["tools"][0]["function"]["name"], "search");
    assert_eq!(openai["messages"][0]["role"], "system");
    assert_eq!(
        openai["messages"][2]["tool_calls"][0]["function"]["arguments"],
        "{\"query\":\"Sam\"}"
    );
    assert_eq!(
        openai["messages"][3],
        json!({ "role": "tool", "tool_call_id": "call-1", "content": "{\"results\":[]}" })
    );
}

#[tokio::test]
async fn an_unrouted_route_never_falls_back_to_another_route() {
    let router = ModelRouter::default().with_chat_model(
        LlmTask::Ask,
        Arc::new(mnemosyne_llm::ScriptedChatModel::new("ask", [])),
        true,
    );
    assert!(matches!(
        router.chat_for(LlmTask::Agent, false),
        Err(LlmError::NotConfigured(LlmTask::Agent))
    ));
    assert!(matches!(
        router.chat_for(LlmTask::Analyze, false),
        Err(LlmError::NotConfigured(LlmTask::Analyze))
    ));
}

#[tokio::test]
async fn ordered_failover_and_owner_controlled_allow_sensitive_work_over_http() {
    let (base_url, server) = start(vec![
        (500, json!({ "error": "upstream down" })),
        (
            200,
            json!({
                "model": "qwen3",
                "choices": [{ "finish_reason": "stop", "message": { "content": "{\"ok\": \"from_second\"}" } }]
            }),
        ),
        (
            200,
            json!({
                "model": "claude-sonnet-4",
                "stop_reason": "end_turn",
                "content": [{ "type": "text", "text": "{\"ok\": \"from_trusted_claude\"}" }]
            }),
        ),
    ])
    .await;
    let mut cfg: LlmConfig = serde_json::from_value(json!({
        "providers": {
            "failing": { "adapter": "openai-compatible", "base_url": format!("{base_url}/failing/v1"), "max_retries": 0, "allow_sensitive": false },
            "untrusted_fast": { "adapter": "openai-compatible", "base_url": format!("{base_url}/fast/v1"), "max_retries": 0, "allow_sensitive": false },
            "trusted_claude": { "adapter": "anthropic", "base_url": base_url, "max_retries": 0, "allow_sensitive": true }
        },
        "tasks": {
            "ask": [
                { "provider": "failing", "model": "bad-model" },
                { "provider": "untrusted_fast", "model": "qwen3" },
                { "provider": "trusted_claude", "model": "claude-sonnet-4" }
            ],
            "analyze": [
                { "provider": "trusted_claude", "model": "claude-sonnet-4" }
            ]
        }
    }))
    .unwrap();
    cfg.providers.get_mut("trusted_claude").unwrap().api_key = Some("sk-trusted".to_owned());

    let router = ModelRouter::from_config(&cfg).unwrap();

    // Non-sensitive `ask` fails over from `failing` -> `untrusted_fast`.
    let normal = router
        .chat_for(LlmTask::Ask, false)
        .unwrap()
        .complete(&extraction_request())
        .await
        .unwrap();
    assert_eq!(normal.text, "{\"ok\": \"from_second\"}");

    // Sensitive `ask` skips `failing` and `untrusted_fast` and routes straight to `trusted_claude`.
    let sensitive = router
        .chat_for(LlmTask::Ask, true)
        .unwrap()
        .complete(&extraction_request())
        .await
        .unwrap();
    assert_eq!(sensitive.text, "{\"ok\": \"from_trusted_claude\"}");

    // `trusted_claude` (anthropic adapter) is allowed for sensitive `analyze`.
    assert!(router.chat_for(LlmTask::Analyze, true).is_ok());

    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].0, "/failing/v1/chat/completions");
    assert_eq!(requests[1].0, "/fast/v1/chat/completions");
    assert_eq!(requests[2].0, "/v1/messages");
}

#[tokio::test]
async fn openai_compatible_transcribes_audio_and_falls_back() {
    /// Content type, authorization and body of each request.
    type Seen = Arc<Mutex<Vec<(String, String, Vec<u8>)>>>;
    let seen: Seen = Arc::default();
    let recorder = seen.clone();
    let router = Router::new()
        .route(
            "/down/v1/audio/transcriptions",
            post(|| async { StatusCode::BAD_REQUEST }),
        )
        .route(
            "/up/v1/audio/transcriptions",
            post(move |headers: HeaderMap, body: axum::body::Bytes| {
                let recorder = recorder.clone();
                async move {
                    let content_type = headers["content-type"].to_str().unwrap().to_owned();
                    let authorization = headers
                        .get("authorization")
                        .map(|value| value.to_str().unwrap().to_owned())
                        .unwrap_or_default();
                    recorder
                        .lock()
                        .unwrap()
                        .push((content_type, authorization, body.to_vec()));
                    axum::Json(json!({ "text": " Call Aram on Friday. " }))
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut config: LlmConfig = serde_json::from_value(json!({
        "providers": {
            "down": { "adapter": "openai-compatible", "base_url": format!("http://{address}/down/v1"), "max_retries": 0 },
            "up": { "adapter": "openai-compatible", "base_url": format!("http://{address}/up/v1") },
            "claude": { "adapter": "anthropic" }
        },
        "tasks": { "transcribe": [
            { "provider": "down", "model": "whisper-1" },
            { "provider": "up", "model": "whisper-large-v3" }
        ] }
    }))
    .unwrap();
    config.providers.get_mut("up").unwrap().api_key = Some("sk-audio".to_owned());
    let transcriber = ModelRouter::from_config(&config)
        .unwrap()
        .transcribe_for(false)
        .unwrap();
    let transcript = transcriber
        .transcribe(&mnemosyne_llm::AudioInput {
            bytes: b"OggS fake opus".to_vec(),
            file_name: "voice.ogg".to_owned(),
            media_type: "audio/ogg".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(transcript.text, "Call Aram on Friday.");
    assert_eq!(transcript.model, "whisper-large-v3");
    let seen = seen.lock().unwrap();
    let (content_type, authorization, body) = &seen[0];
    assert!(content_type.starts_with("multipart/form-data; boundary="));
    assert_eq!(authorization, "Bearer sk-audio");
    let body = String::from_utf8_lossy(body);
    assert!(body.contains("filename=\"voice.ogg\""), "{body}");
    assert!(body.contains("OggS fake opus"));
    assert!(body.contains("name=\"model\"\r\n\r\nwhisper-large-v3"));

    // Claude does not transcribe; the route says so.
    let refused = mnemosyne_llm::check_route(
        mnemosyne_llm::LlmTask::Transcribe,
        &mnemosyne_llm::ModelTarget::new("claude", "claude-opus-5-5"),
        &config.providers["claude"],
    );
    assert!(refused.unwrap_err().contains("cannot transcribe"));
    assert!(ModelRouter::default().transcribe_for(false).is_err());
}
