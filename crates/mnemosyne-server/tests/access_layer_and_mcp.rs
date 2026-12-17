use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::sync::Arc;

use chrono::NaiveDate;
use mnemosyne_cli::{
    CliCommitmentsFilter, CliPage, CliProposalOutcome, CliReviewDecision, CliReviewInboxRequest,
    CliSearchRequest, CliWriteInboxRequest, MnemosyneRestClient,
};
use mnemosyne_core::ClaimAttribution;
use mnemosyne_okf::{Document, Frontmatter};
use mnemosyne_server::{MnemosyneService, ServerConfig, build_router};
use mnemosyne_store::{Committer, EntryPath, Vault};
use reqwest::Client;
use serde_json::{Value, json};
use tokio::net::TcpListener;

const OWNER_TOKEN: &str = "mnem_owner_secret_for_tests_0001";

struct RunningTestServer {
    base_url: String,
    config: ServerConfig,
    service: Arc<MnemosyneService>,
    _temp_dir: tempfile::TempDir,
}

fn seed_entry(entry_type: &str, title: &str, body: &str, due: Option<&str>) -> Document {
    let mut frontmatter = Frontmatter::new(entry_type);
    frontmatter.title = Some(title.to_owned());
    frontmatter.status = Some("active".to_owned());
    frontmatter.sources = vec!["seed:fixture".to_owned()];
    if let Some(due_date) = due {
        frontmatter.extra.insert(
            "due".to_owned(),
            serde_yaml_ng::Value::String(due_date.to_owned()),
        );
    }
    Document::new(frontmatter, body)
}

fn note(entry_type: &str, title: &str, body: &str) -> CliWriteInboxRequest {
    CliWriteInboxRequest {
        entry_type: entry_type.to_owned(),
        title: title.to_owned(),
        body: body.to_owned(),
        attribution: None,
        sources: Vec::new(),
        target_path: None,
        stale_after: None,
        due: None,
        extra: BTreeMap::new(),
    }
}

fn search(query: &str) -> CliSearchRequest {
    CliSearchRequest {
        query: query.to_owned(),
        entry_types: Vec::new(),
        include_inbox: false,
        include_archived: false,
        as_of_date: None,
        limit: None,
        offset: None,
    }
}

fn review(inbox_path: &str, decision: CliReviewDecision) -> CliReviewInboxRequest {
    CliReviewInboxRequest {
        inbox_path: inbox_path.to_owned(),
        decision,
        destination_path: None,
        title: None,
        body: None,
        entry_type: None,
        stale_after: None,
        merge_into: None,
    }
}

async fn start_test_server() -> RunningTestServer {
    let temp_dir = tempfile::tempdir().unwrap();
    let state = temp_dir.path().join("state");
    let mut config = ServerConfig::in_state_dir(&state);
    config.raw_archive_path = Some(state.join("raw"));
    config.owner_token = Some(OWNER_TOKEN.to_owned());
    config.committer_name = "memory-test".to_owned();
    config.committer_email = "memory-test@localhost".to_owned();

    // The vault exists before the server first starts, as after an upgrade.
    let vault = Vault::init_or_open(&config.vault(), Committer::default()).unwrap();
    vault
        .write(
            &EntryPath::new("people/sam.md").unwrap(),
            &seed_entry(
                "person",
                "Sam Karapetyan",
                "Collaborates on [[projects/atlas]] architecture.\n",
                None,
            ),
            "Seed Sam",
        )
        .unwrap();
    vault
        .write(
            &EntryPath::new("commitments/existing.md").unwrap(),
            &seed_entry(
                "commitment",
                "Review design notes",
                "Send feedback to [[people/sam]].\n",
                Some("2027-01-10"),
            ),
            "Seed a commitment",
        )
        .unwrap();

    let service = Arc::new(MnemosyneService::from_config(&config).await.unwrap());
    let router = build_router(Arc::clone(&service));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    RunningTestServer {
        base_url: format!("http://{local_addr}"),
        config,
        service,
        _temp_dir: temp_dir,
    }
}

#[tokio::test]
async fn only_the_owner_token_gets_in() {
    let server = start_test_server().await;
    let http = Client::new();

    let token_file = server.config.state_dir().join("admin.token");
    assert_eq!(
        fs::read_to_string(&token_file).unwrap().trim(),
        OWNER_TOKEN,
        "the owner token is where clients read it"
    );

    let entry_url = format!("{}/v1/entries/people/sam.md", server.base_url);
    let without_token = http.get(&entry_url).send().await.unwrap();
    assert_eq!(without_token.status().as_u16(), 401);
    let wrong_scheme = http
        .get(&entry_url)
        .header("authorization", format!("Basic {OWNER_TOKEN}"))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_scheme.status().as_u16(), 401);

    let wrong_client = MnemosyneRestClient::new(&server.base_url, "mnem_not_the_owner").unwrap();
    for status in [
        wrong_client
            .read_entry("people/sam.md")
            .await
            .unwrap_err()
            .http_status(),
        wrong_client
            .search(&search("Sam"))
            .await
            .unwrap_err()
            .http_status(),
        wrong_client
            .write_inbox(&note("note", "Intrusion", "Must be refused.\n"))
            .await
            .unwrap_err()
            .http_status(),
        wrong_client
            .list_commitments(CliCommitmentsFilter::default())
            .await
            .unwrap_err()
            .http_status(),
        wrong_client
            .admin_overview()
            .await
            .unwrap_err()
            .http_status(),
    ] {
        assert_eq!(status, Some(401));
    }

    let owner = MnemosyneRestClient::new(&server.base_url, OWNER_TOKEN).unwrap();
    let sam = owner.read_entry("people/sam.md").await.unwrap();
    assert_eq!(sam.title.as_deref(), Some("Sam Karapetyan"));
    let session = owner.session().await.unwrap();
    assert!(!session.entry_types.is_empty());

    // A missing entry is a 404 for the owner, never a 403.
    assert_eq!(
        owner
            .read_entry("does-not-exist.md")
            .await
            .unwrap_err()
            .http_status(),
        Some(404)
    );

    // MCP refuses a wrong token at the HTTP layer.
    let mcp_refused = http
        .post(format!("{}/mcp", server.base_url))
        .bearer_auth("mnem_not_the_owner")
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
        .send()
        .await
        .unwrap();
    assert_eq!(mcp_refused.status().as_u16(), 401);
}

#[tokio::test]
async fn rest_inbox_review_promotion_and_disposable_index_end_to_end() {
    let server = start_test_server().await;
    let owner = MnemosyneRestClient::new(&server.base_url, OWNER_TOKEN).unwrap();

    // Progressive disclosure: reading the root `index.md` works.
    let root_index = owner.read_entry("index.md").await.unwrap();
    assert_eq!(root_index.entry_type, "index");
    assert!(root_index.body.contains("Knowledge vault"));

    let proposed_commitment = owner
        .write_inbox(&CliWriteInboxRequest {
            sources: vec!["chat:session-77#msg-4".to_owned()],
            target_path: Some("commitments/m2-benchmark.md".to_owned()),
            stale_after: NaiveDate::from_ymd_opt(2027, 2, 1),
            due: NaiveDate::from_ymd_opt(2027, 1, 5),
            extra: BTreeMap::from([("x-priority".to_owned(), json!("high"))]),
            ..note(
                "commitment",
                "Deliver M2 benchmark summary",
                "Share latency numbers with [[people/sam|Sam]].\n",
            )
        })
        .await
        .unwrap();
    assert_eq!(proposed_commitment.outcome, CliProposalOutcome::Proposed);
    assert_eq!(
        proposed_commitment.attribution,
        ClaimAttribution::StatedByOwner,
        "what the owner writes over REST is their own statement"
    );
    assert_eq!(
        proposed_commitment.inbox_path.as_deref(),
        Some("inbox/m2-benchmark.md")
    );

    let proposed_noise = owner
        .write_inbox(&CliWriteInboxRequest {
            attribution: Some(ClaimAttribution::AiInferred),
            ..note(
                "preference",
                "Prefers Comic Sans everywhere",
                "Hallucinated font preference.\n",
            )
        })
        .await
        .unwrap();

    // Unreviewed inbox items do not show up in search.
    let before_review = owner
        .search(&search("benchmark latency Comic Sans"))
        .await
        .unwrap();
    assert!(before_review.hits.is_empty());

    let inbox_listing = owner.list_inbox(CliPage::default()).await.unwrap();
    assert_eq!(inbox_listing.items.len(), 2);

    let accepted = owner
        .review_inbox(&CliReviewInboxRequest {
            title: Some("Deliver verified M2 benchmark summary".to_owned()),
            ..review(
                proposed_commitment.inbox_path.as_deref().unwrap(),
                CliReviewDecision::Accept,
            )
        })
        .await
        .unwrap();
    assert_eq!(accepted.final_path, "commitments/m2-benchmark.md");
    assert_eq!(accepted.status, "active");
    assert_eq!(accepted.reviewed_by, "owner");

    let rejected = owner
        .review_inbox(&review(
            proposed_noise.inbox_path.as_deref().unwrap(),
            CliReviewDecision::Reject,
        ))
        .await
        .unwrap();
    assert!(rejected.final_path.starts_with("archive/inbox/"));
    assert_eq!(rejected.status, "archived");
    assert!(
        owner
            .list_inbox(CliPage::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );

    // The promoted commitment keeps custom keys and links to Sam.
    let active_entry = owner
        .read_entry("commitments/m2-benchmark.md")
        .await
        .unwrap();
    assert_eq!(
        active_entry.title.as_deref(),
        Some("Deliver verified M2 benchmark summary")
    );
    assert_eq!(active_entry.extra.get("x-priority"), Some(&json!("high")));

    let sam_entry = owner.read_entry("people/sam.md").await.unwrap();
    assert!(
        sam_entry
            .backlinks
            .contains(&"commitments/m2-benchmark.md".to_owned()),
        "backlinks: {:?}",
        sam_entry.backlinks
    );

    let commitments = owner
        .list_commitments(CliCommitmentsFilter::default())
        .await
        .unwrap();
    assert_eq!(commitments.commitments.len(), 2);
    // Due 2027-01-05 sorts ahead of the existing 2027-01-10.
    assert_eq!(
        commitments.commitments[0].path,
        "commitments/m2-benchmark.md"
    );

    // Delete the index and restart: it is rebuilt from git.
    let before_wipe = owner.search(&search("benchmark latency")).await.unwrap();
    assert_eq!(before_wipe.hits.len(), 1);

    drop(server.service);
    fs::remove_file(&server.config.index_db_path).unwrap();
    let restarted = MnemosyneService::from_config(&server.config).await.unwrap();
    let rebuilt = restarted
        .search(
            Some(OWNER_TOKEN),
            mnemosyne_server::api_types::SearchRequest {
                query: "benchmark latency".to_owned(),
                entry_types: Vec::new(),
                include_inbox: false,
                include_archived: false,
                as_of_date: None,
                limit: None,
                offset: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(rebuilt.hits.len(), 1);
    assert_eq!(rebuilt.hits[0].path, "commitments/m2-benchmark.md");
}

async fn mcp_rpc(http: &Client, base_url: &str, id: i64, method: &str, params: Value) -> Value {
    let response = http
        .post(format!("{base_url}/mcp"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    response.json::<Value>().await.unwrap()
}

async fn call_tool(http: &Client, base_url: &str, id: i64, name: &str, arguments: Value) -> Value {
    let reply = mcp_rpc(
        http,
        base_url,
        id,
        "tools/call",
        json!({ "name": name, "arguments": arguments }),
    )
    .await;
    assert!(reply.get("error").is_none(), "`{name}` failed: {reply}");
    reply["result"]["structuredContent"].clone()
}

#[tokio::test]
async fn mcp_over_http_exposes_every_tool_end_to_end() {
    let server = start_test_server().await;
    let http = Client::new();
    let base_url = server.base_url.as_str();

    let unauthenticated = http
        .post(format!("{base_url}/mcp"))
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthenticated.status().as_u16(), 401);

    let init_reply = mcp_rpc(
        &http,
        base_url,
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "test-mcp-client", "version": "1.0.0" }
        }),
    )
    .await;
    assert_eq!(init_reply["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(
        init_reply["result"]["serverInfo"]["name"],
        "mnemosyne-server"
    );

    let notification = http
        .post(format!("{base_url}/mcp"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .send()
        .await
        .unwrap();
    assert_eq!(notification.status().as_u16(), 202);

    let tools_reply = mcp_rpc(&http, base_url, 2, "tools/list", json!({})).await;
    let tool_names: BTreeSet<&str> = tools_reply["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        tool_names,
        BTreeSet::from([
            "search",
            "read",
            "update_entry",
            "delete_entry",
            "remember",
            "ingest",
            "ingest_file",
            "transcribe",
            "list_commitments",
            "complete_commitment",
            "converse",
            "review_inbox",
            "graph",
            "ingest_jobs",
            "ingest_job",
            "cancel_ingest_job",
            "set_reminder",
            "upcoming_reminders",
            "cancel_reminder",
            "snooze_reminder",
            "reminder_done",
            "whoami",
            "reminder_settings",
            "list_reminders",
            "admin_overview",
            "administer",
            "provider_models",
            "admin_history",
        ])
    );

    // What an agent remembers is its inference unless it says otherwise.
    let remembered = call_tool(
        &http,
        base_url,
        3,
        "remember",
        json!({
            "entry_type": "commitment",
            "title": "Prepare NixOS module draft",
            "body": "Follow up with [[people/sam]] on Caddy loopback port.\n",
            "sources": ["mcp:claude-code/turn-12"],
            "due": "2027-01-08"
        }),
    )
    .await;
    assert_eq!(remembered["attribution"], "ai-inferred");
    let inbox_path = remembered["inbox_path"].as_str().unwrap().to_owned();

    let listed = call_tool(
        &http,
        base_url,
        4,
        "review_inbox",
        json!({ "action": "list" }),
    )
    .await;
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);

    let accepted = call_tool(
        &http,
        base_url,
        5,
        "review_inbox",
        json!({ "action": "accept", "inbox_path": inbox_path }),
    )
    .await;
    assert_eq!(accepted["status"], "active");
    let promoted_path = accepted["final_path"].as_str().unwrap().to_owned();

    let found = call_tool(
        &http,
        base_url,
        6,
        "search",
        json!({ "query": "Caddy loopback NixOS" }),
    )
    .await;
    let hits = found["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["path"], promoted_path);

    let read = call_tool(&http, base_url, 7, "read", json!({ "path": promoted_path })).await;
    assert_eq!(read["outgoing_links"], json!(["people/sam"]));
    assert_eq!(read["links"]["people/sam"], "people/sam.md");

    let commitments = call_tool(&http, base_url, 8, "list_commitments", json!({})).await;
    assert_eq!(commitments["commitments"].as_array().unwrap().len(), 2);

    let graph = call_tool(&http, base_url, 9, "graph", json!({})).await;
    let node_ids: Vec<&str> = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["id"].as_str().unwrap())
        .collect();
    assert!(node_ids.contains(&"people/sam.md"), "nodes: {node_ids:?}");

    // Arguments of the old shape are refused, not ignored.
    let with_space = mcp_rpc(
        &http,
        base_url,
        10,
        "tools/call",
        json!({ "name": "read", "arguments": { "space": "home", "path": "people/sam.md" } }),
    )
    .await;
    assert_eq!(with_space["error"]["code"], -32602, "{with_space}");

    // Entries are renamed and deleted through MCP too.
    let moved = call_tool(
        &http,
        base_url,
        11,
        "update_entry",
        json!({ "path": "people/sam.md", "new_path": "people/sam-lee.md", "title": "Sam Lee" }),
    )
    .await;
    assert_eq!(moved["path"], "people/sam-lee.md", "{moved}");
    let read = call_tool(
        &http,
        base_url,
        12,
        "read",
        json!({ "path": promoted_path }),
    )
    .await;
    assert_eq!(read["outgoing_links"], json!(["people/sam-lee"]));
    let deleted = call_tool(
        &http,
        base_url,
        13,
        "delete_entry",
        json!({ "path": "people/sam-lee.md" }),
    )
    .await;
    assert_eq!(
        deleted["dangling_links_from"],
        json!(["commitments/existing.md", promoted_path])
    );
}
