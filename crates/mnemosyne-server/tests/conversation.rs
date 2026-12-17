//! The assistant over HTTP and MCP, with a scripted agent model: it answers
//! from the vault, proposes what it is told to the inbox, and cannot reach
//! tools outside its set.

use std::sync::Arc;

use mnemosyne_cli::{CliConverseTurn, MnemosyneRestClient};
use mnemosyne_llm::{
    ConversationMessage, HashingEmbedder, ModelRouter, ScriptedChatModel, ToolCall,
};
use mnemosyne_okf::{Document, Frontmatter};
use mnemosyne_server::{MnemosyneService, ServerConfig, build_router};
use mnemosyne_store::{Committer, EntryPath, Vault};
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
async fn the_assistant_answers_from_the_vault_and_proposes_what_it_is_told() {
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("state");
    let mut config = ServerConfig::in_state_dir(&state);
    config.owner_token = Some(OWNER_TOKEN.to_owned());
    config.owner_names = vec!["Khachatur".to_owned()];
    {
        let vault = Vault::init_or_open(&config.vault(), Committer::default()).unwrap();
        let mut frontmatter = Frontmatter::new("person");
        frontmatter.title = Some("Ruzanna".to_owned());
        frontmatter.status = Some("active".to_owned());
        vault
            .write(
                &EntryPath::new("entries/people/ruzanna.md").unwrap(),
                &Document::new(
                    frontmatter,
                    "Junior firmware engineer on the radar project.\n",
                ),
                "seed",
            )
            .unwrap();
    }
    let agent = Arc::new(ScriptedChatModel::new("agent", []));
    let router = ModelRouter::default()
        .with_agent_model(agent.clone())
        .with_embedder(Arc::new(HashingEmbedder::new(256)));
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
            .any(|tool| tool.name == "remember")
    );
    assert!(
        !second_request
            .tools
            .iter()
            .any(|tool| tool.name == "delete_entry"
                || tool.name == "update_entry"
                || tool.name == "administer"
                || tool.name == "converse"),
        "no direct edits, administration or itself"
    );
    let ConversationMessage::ToolResults(results) = &second_request.messages[2] else {
        panic!("the search results follow the call");
    };
    assert!(!results[0].is_error);
    assert!(results[0].content.contains("entries/people/ruzanna.md"));

    // News: the model proposes it; a tool outside its set and bad
    // arguments come back as errors it can read.
    agent.push_turn(
        "Noting that.",
        vec![
            call(
                "c2",
                "remember",
                json!({
                    "entry_type": "person",
                    "title": "Ruzanna moved to the PoC team",
                    "body": "[[entries/people/ruzanna]] now works in the PoC team.",
                    "attribution": "stated-by-owner"
                }),
            ),
            call(
                "c3",
                "delete_entry",
                json!({ "path": "entries/people/ruzanna.md" }),
            ),
            call("c4", "read", json!("not an object")),
        ],
    );
    agent.push_turn("I proposed it for your inbox.", vec![]);
    let answer = client
        .converse(&[
            CliConverseTurn::owner("What does Ruzanna do?"),
            CliConverseTurn::assistant("Ruzanna is a junior firmware engineer."),
            CliConverseTurn::owner("She moved to the PoC team."),
        ])
        .await
        .unwrap();
    assert_eq!(answer.reply, "I proposed it for your inbox.");
    let outcomes: Vec<_> = answer
        .actions
        .iter()
        .map(|action| (action.tool.as_str(), action.ok))
        .collect();
    assert_eq!(
        outcomes,
        [("remember", true), ("delete_entry", false), ("read", false)]
    );
    assert!(
        answer.actions[1]
            .error
            .as_deref()
            .unwrap()
            .contains("no tool")
    );
    let inbox = client
        .list_inbox(mnemosyne_cli::CliPage {
            limit: None,
            offset: None,
        })
        .await
        .unwrap();
    assert_eq!(inbox.items.len(), 1);
    assert_eq!(
        inbox.items[0].attribution,
        Some(mnemosyne_core::ClaimAttribution::StatedByOwner)
    );
    assert!(
        Vault::init_or_open(&config.vault(), Committer::default())
            .unwrap()
            .read(&EntryPath::new("entries/people/ruzanna.md").unwrap())
            .is_ok(),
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

    // The owner's instructions follow the built-in prompt, which the
    // overview shows as it reads.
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
