//! The assistant over HTTP and MCP, with a scripted agent model: it answers
//! from `memory.turso`, queries entities/history, and cannot reach tools
//! outside `ASSISTANT_TOOLS`.

use std::sync::Arc;

use mnemosyne_cli::{CliConverseTurn, CliCreateEntryRequest, MnemosyneRestClient};
use mnemosyne_llm::{
    ConversationMessage, HashingEmbedder, LlmTask, ModelRouter, ScriptedChatModel, ToolCall,
};
use mnemosyne_server::{MnemosyneService, ServerConfig, build_router};
use serde_json::json;
use tokio::net::TcpListener;

const OWNER_TOKEN: &str = "mnem_owner_converse_secret_01";

fn call(id: &str, name: &str, input: serde_json::Value) -> ToolCall {
    ToolCall {
        id: id.to_owned(),
        name: name.to_owned(),
        input,
    }
}

#[tokio::test]
async fn the_assistant_answers_from_memory_and_is_restricted_to_safe_tools() {
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("state");
    let mut config = ServerConfig::in_state_dir(&state);
    config.owner_token = Some(OWNER_TOKEN.to_owned());
    config.owner_names = vec!["Khachatur".to_owned()];

    let agent = Arc::new(ScriptedChatModel::new("agent", []));
    let router = ModelRouter::default()
        .with_chat_model(LlmTask::Agent, agent.clone(), false)
        .with_embedder(Arc::new(HashingEmbedder::new(256)), false);
    let service = Arc::new(
        MnemosyneService::from_config_with_models(&config, router)
            .await
            .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = build_router(service.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let base_url = format!("http://{address}");
    let client = MnemosyneRestClient::new(&base_url, OWNER_TOKEN).unwrap();

    let ruzanna = client
        .create_entry(&CliCreateEntryRequest {
            entry_type: "person".to_owned(),
            title: "Ruzanna".to_owned(),
            slug: Some("ruzanna".to_owned()),
            body: "Junior firmware engineer on the radar project.".to_owned(),
            status: None,
            sensitive: false,
            attribution: None,
            author: None,
            stale_after: None,
            fields: [("role".to_owned(), json!("Junior firmware engineer"))]
                .into_iter()
                .collect(),
            sources: Vec::new(),
            aliases: Vec::new(),
            valid_from: None,
        })
        .await
        .unwrap();

    // A question: the model searches, then answers.
    agent.push_turn(
        "",
        vec![call("c1", "search", json!({ "query": "Ruzanna" }))],
    );
    agent.push_turn(
        "Ruzanna is a junior firmware engineer on the radar project.",
        vec![],
    );
    let answer = client
        .converse(&[CliConverseTurn::owner("What does Ruzanna do?")])
        .await
        .unwrap();
    assert_eq!(
        answer.reply,
        "Ruzanna is a junior firmware engineer on the radar project."
    );
    assert_eq!(answer.actions.len(), 1);
    assert!(answer.actions[0].ok);
    let second_request = &agent.conversations()[1];
    assert!(second_request.system.contains("Khachatur"));
    assert!(
        second_request
            .tools
            .iter()
            .any(|tool| tool.name == "get_entry")
    );
    assert!(
        second_request
            .tools
            .iter()
            .any(|tool| tool.name == "resolve_entity")
    );
    assert!(
        !second_request
            .tools
            .iter()
            .any(|tool| tool.name == "delete_entry"
                || tool.name == "update_entry"
                || tool.name == "merge_entities"
                || tool.name == "administer"
                || tool.name == "converse"),
        "no direct edits, merges, administration or itself"
    );
    let ConversationMessage::ToolResults(results) = &second_request.messages[2] else {
        panic!("the search results follow the call");
    };
    assert!(!results[0].is_error);
    assert!(results[0].content.contains(&ruzanna.entry_id));

    // Read + resolve work; tools outside the assistant set and bad arguments fail safely.
    agent.push_turn(
        "Checked.",
        vec![
            call(
                "c2",
                "resolve_entity",
                json!({ "query": "Ruzanna", "entry_type": "person" }),
            ),
            call(
                "c3",
                "delete_entry",
                json!({ "entry_id": ruzanna.entry_id }),
            ),
            call("c4", "get_entry", json!("not an object")),
        ],
    );
    agent.push_turn("I checked Ruzanna's profile.", vec![]);
    let answer = client
        .converse(&[
            CliConverseTurn::owner("What does Ruzanna do?"),
            CliConverseTurn::assistant("Ruzanna is a junior firmware engineer."),
            CliConverseTurn::owner("Resolve her entity record."),
        ])
        .await
        .unwrap();
    assert_eq!(answer.reply, "I checked Ruzanna's profile.");
    let outcomes: Vec<_> = answer
        .actions
        .iter()
        .map(|action| (action.tool.as_str(), action.ok))
        .collect();
    assert_eq!(
        outcomes,
        [
            ("resolve_entity", true),
            ("delete_entry", false),
            ("get_entry", false)
        ]
    );
    assert!(
        answer.actions[1]
            .error
            .as_deref()
            .unwrap()
            .contains("no tool")
    );
    assert_eq!(
        client.get_entry(&ruzanna.entry_id).await.unwrap().title,
        "Ruzanna",
        "the entry is still there"
    );

    // The same through MCP; a request that does not end with the owner is refused.
    agent.push_turn("Hello.", vec![]);
    let http = reqwest::Client::new();
    let mcp = |arguments: serde_json::Value| {
        http.post(format!("{base_url}/mcp"))
            .bearer_auth(OWNER_TOKEN)
            .json(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "converse", "arguments": arguments }
            }))
            .send()
    };
    let reply: serde_json::Value = mcp(json!({ "messages": [{ "role": "user", "text": "Hi" }] }))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reply["result"]["structuredContent"]["reply"], "Hello.");
    let refused: serde_json::Value =
        mcp(json!({ "messages": [{ "role": "assistant", "text": "Hi" }] }))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
    assert_eq!(refused["error"]["code"], -32602);

    // A model that never stops calling tools is cut off.
    for step in 0..12 {
        agent.push_turn("", vec![call(&format!("loop{step}"), "whoami", json!({}))]);
    }
    let answer = client
        .converse(&[CliConverseTurn::owner("Loop.")])
        .await
        .unwrap();
    assert!(answer.reply.contains("too many steps"));
    assert_eq!(answer.actions.len(), 12);

    // The owner's instructions follow the built-in prompt.
    client
        .administer(&json!({
            "action": "set_instructions",
            "task": "assistant",
            "text": "Answer in Armenian.\n"
        }))
        .await
        .unwrap();
    agent.push_turn("Բարև", vec![]);
    client
        .converse(&[CliConverseTurn::owner("Hi")])
        .await
        .unwrap();
    let system = agent.conversations().last().unwrap().system.clone();
    assert!(
        system.ends_with("always hold:\nAnswer in Armenian."),
        "{system}"
    );
    let overview = client.admin_overview().await.unwrap();
    assert_eq!(
        overview["settings"]["instructions"]["assistant"],
        "Answer in Armenian."
    );
    let builtin = overview["catalog"]["builtin_prompts"]["assistant"]
        .as_str()
        .unwrap();
    assert!(builtin.contains("Khachatur") && !builtin.contains("Armenian"));
    assert!(
        overview["catalog"]["builtin_prompts"]["extraction"]
            .as_str()
            .unwrap()
            .contains("verbatim")
    );
    client
        .administer(&json!({ "action": "set_instructions", "task": "assistant" }))
        .await
        .unwrap();
    agent.push_turn("Hello.", vec![]);
    client
        .converse(&[CliConverseTurn::owner("Hi")])
        .await
        .unwrap();
    assert!(
        !agent
            .conversations()
            .last()
            .unwrap()
            .system
            .contains("Armenian")
    );

    // Without a model, the assistant is not configured.
    let unconfigured = Arc::new(
        MnemosyneService::from_config_with_models(&config, ModelRouter::default())
            .await
            .unwrap(),
    );
    let refused = unconfigured
        .converse(
            Some(OWNER_TOKEN),
            serde_json::from_value(json!({ "messages": [{ "role": "user", "text": "Hi" }] }))
                .unwrap(),
        )
        .await;
    assert!(refused.is_err());
}

#[tokio::test]
async fn converse_reroutes_or_refuses_when_tool_reads_sensitive_entry() {
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("state");
    let mut config = ServerConfig::in_state_dir(&state);
    config.owner_token = Some(OWNER_TOKEN.to_owned());

    let untrusted = Arc::new(ScriptedChatModel::new("untrusted", []));
    let trusted = Arc::new(ScriptedChatModel::new("trusted", []));
    let router = ModelRouter::default().with_chat_route(
        LlmTask::Agent,
        [
            (
                untrusted.clone() as Arc<dyn mnemosyne_llm::ChatModel>,
                false,
            ),
            (trusted.clone() as Arc<dyn mnemosyne_llm::ChatModel>, true),
        ],
    );
    let service = Arc::new(
        MnemosyneService::from_config_with_models(&config, router)
            .await
            .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = build_router(service.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = MnemosyneRestClient::new(format!("http://{address}"), OWNER_TOKEN).unwrap();

    let secret = client
        .create_entry(&CliCreateEntryRequest {
            entry_type: "person".to_owned(),
            title: "Secret Contact".to_owned(),
            slug: None,
            body: "Top secret phone number 555-0199.".to_owned(),
            status: None,
            sensitive: true,
            attribution: None,
            author: None,
            stale_after: None,
            fields: Default::default(),
            sources: Vec::new(),
            aliases: Vec::new(),
            valid_from: None,
        })
        .await
        .unwrap();

    untrusted.push_turn(
        "",
        vec![call(
            "s1",
            "get_entry",
            json!({ "entry_id": secret.entry_id }),
        )],
    );
    trusted.push_turn("Read securely.", vec![]);
    let answer = client
        .converse(&[CliConverseTurn::owner("Check Secret Contact")])
        .await
        .unwrap();
    assert_eq!(answer.reply, "Read securely.");
    assert_eq!(untrusted.conversations().len(), 1);
    assert_eq!(trusted.conversations().len(), 1);
    assert!(
        trusted.conversations()[0]
            .messages
            .iter()
            .any(|msg| matches!(msg, ConversationMessage::ToolResults(res) if res[0].content.contains("555-0199")))
    );
}
