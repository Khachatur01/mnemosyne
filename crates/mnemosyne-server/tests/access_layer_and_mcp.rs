use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::sync::Arc;

use chrono::NaiveDate;
use mnemosyne_cli::{
    CliCreateEntryRequest, CliMergeEntitiesRequest, CliPage, CliResolveEntityResponse,
    CliSearchRequest, MnemosyneRestClient,
};
use mnemosyne_core::ClaimAttribution;
use mnemosyne_server::{MnemosyneService, ServerConfig, build_router};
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

fn create_request(entry_type: &str, title: &str, body: &str) -> CliCreateEntryRequest {
    CliCreateEntryRequest {
        entry_type: entry_type.to_owned(),
        title: title.to_owned(),
        slug: None,
        body: body.to_owned(),
        status: None,
        sensitive: false,
        attribution: None,
        author: None,
        stale_after: None,
        fields: BTreeMap::new(),
        sources: vec!["seed:fixture".to_owned()],
        aliases: Vec::new(),
        valid_from: None,
    }
}

fn search(query: &str) -> CliSearchRequest {
    CliSearchRequest {
        query: query.to_owned(),
        entry_types: Vec::new(),
        is_entity: None,
        include_archived: false,
        as_of_date: None,
        limit: None,
        offset: None,
    }
}

async fn start_test_server() -> RunningTestServer {
    let temp_dir = tempfile::tempdir().unwrap();
    let state = temp_dir.path().join("state");
    let mut config = ServerConfig::in_state_dir(&state);
    config.raw_archive_path = Some(state.join("raw"));
    config.owner_token = Some(OWNER_TOKEN.to_owned());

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

    let owner = MnemosyneRestClient::new(&server.base_url, OWNER_TOKEN).unwrap();
    let sam = owner
        .create_entry(&create_request(
            "person",
            "Sam Karapetyan",
            "Collaborates on Atlas architecture.",
        ))
        .await
        .unwrap();

    let entry_url = format!("{}/v1/entries/{}", server.base_url, sam.entry_id);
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
            .get_entry(&sam.entry_id)
            .await
            .unwrap_err()
            .http_status(),
        wrong_client
            .search(&search("Sam"))
            .await
            .unwrap_err()
            .http_status(),
        wrong_client
            .create_entry(&create_request("decision", "Intrusion", "Must be refused."))
            .await
            .unwrap_err()
            .http_status(),
        wrong_client
            .list_reminders(CliPage::default())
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

    let fetched = owner.get_entry(&sam.entry_id).await.unwrap();
    assert_eq!(fetched.title, "Sam Karapetyan");
    assert!(fetched.is_entity);
    let session = owner.session().await.unwrap();
    assert!(!session.entry_types.is_empty());

    // A missing entry is a 404 for the owner, never a 403.
    assert_eq!(
        owner
            .get_entry("ent_01ARZ3NDEKTSV4RRFFQ69G5FAV")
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
async fn rest_m1_entities_fields_history_merge_and_restart_end_to_end() {
    let server = start_test_server().await;
    let owner = MnemosyneRestClient::new(&server.base_url, OWNER_TOKEN).unwrap();

    // 1. Two Arams: same alias disambiguates as `ambiguous`, unique phone/surname as `exact`.
    let aram_g = owner
        .create_entry(&CliCreateEntryRequest {
            aliases: vec!["Aram".to_owned()],
            fields: BTreeMap::from([
                ("phone".to_owned(), json!("+374-91-000111")),
                ("shoe_size".to_owned(), json!(42)),
                ("dietary".to_owned(), json!(["vegetarian"])),
                ("role".to_owned(), json!("Junior Engineer")),
            ]),
            valid_from: NaiveDate::from_ymd_opt(2025, 1, 1),
            ..create_request("person", "Aram Grigoryan", "Firmware engineer in Yerevan.")
        })
        .await
        .unwrap();
    assert_eq!(
        aram_g.attribution,
        ClaimAttribution::StatedByOwner,
        "REST writes default to owner statements"
    );
    assert_eq!(aram_g.fields.get("shoe_size"), Some(&json!(42)));
    assert_eq!(aram_g.fields.get("dietary"), Some(&json!(["vegetarian"])));

    let aram_p = owner
        .create_entry(&CliCreateEntryRequest {
            aliases: vec!["Aram".to_owned()],
            fields: BTreeMap::from([("phone".to_owned(), json!("+374-91-000222"))]),
            ..create_request("person", "Aram Petrosyan", "Product designer.")
        })
        .await
        .unwrap();

    match owner.resolve_entity("Aram", Some("person")).await.unwrap() {
        CliResolveEntityResponse::Ambiguous { candidates } => {
            let ids: BTreeSet<String> = candidates.into_iter().map(|c| c.entry_id).collect();
            assert_eq!(
                ids,
                BTreeSet::from([aram_g.entry_id.clone(), aram_p.entry_id.clone()])
            );
        }
        other => panic!("expected ambiguous resolution, got {other:?}"),
    }

    match owner
        .resolve_entity("+374-91-000222", Some("person"))
        .await
        .unwrap()
    {
        CliResolveEntityResponse::Exact { entity } => {
            assert_eq!(entity.entry_id, aram_p.entry_id);
        }
        other => panic!("expected exact match via match_key phone, got {other:?}"),
    }

    // 2. Temporal field history over REST (`entity_history?field=role&as_of=...`).
    let promoted = owner
        .update_entry(
            &aram_g.entry_id,
            &json!({
                "fields": { "role": "Senior Engineer" },
                "valid_from": "2026-06-01"
            }),
        )
        .await
        .unwrap();
    assert_eq!(promoted.fields.get("role"), Some(&json!("Senior Engineer")));

    let in_2025 = owner
        .entity_history(
            &aram_g.entry_id,
            Some("role"),
            NaiveDate::from_ymd_opt(2025, 12, 1),
        )
        .await
        .unwrap();
    assert_eq!(in_2025.records.len(), 1);
    assert_eq!(in_2025.records[0].value, json!("Junior Engineer"));

    let in_2026 = owner
        .entity_history(
            &aram_g.entry_id,
            Some("role"),
            NaiveDate::from_ymd_opt(2026, 7, 1),
        )
        .await
        .unwrap();
    assert_eq!(in_2026.records.len(), 1);
    assert_eq!(in_2026.records[0].value, json!("Senior Engineer"));

    // 3. Atomic merge_entities rewrites links, bodies, aliases, and fields.
    let duplicate_aram = owner
        .create_entry(&CliCreateEntryRequest {
            aliases: vec!["Aramchik".to_owned()],
            fields: BTreeMap::from([("org".to_owned(), json!("Ephen Labs"))]),
            ..create_request("person", "Aram G.", "Duplicate note for Aram.")
        })
        .await
        .unwrap();

    let decision = owner
        .create_entry(&create_request(
            "decision",
            "Hardware review owner",
            &format!("Assign review to [[{}|Aram]].", duplicate_aram.entry_id),
        ))
        .await
        .unwrap();

    let merged = owner
        .merge_entities(&CliMergeEntitiesRequest {
            source_id: duplicate_aram.entry_id.clone(),
            target_id: aram_g.entry_id.clone(),
            merged_body: None,
        })
        .await
        .unwrap();
    assert_eq!(merged.target_id, aram_g.entry_id);
    assert_eq!(merged.links_rewritten, 1);
    assert_eq!(
        merged.updated_entries,
        std::slice::from_ref(&decision.entry_id)
    );
    assert!(merged.target.aliases.contains(&"aram g.".to_owned()));
    assert!(merged.target.aliases.contains(&"aramchik".to_owned()));
    assert_eq!(merged.target.fields.get("org"), Some(&json!("Ephen Labs")));

    let archived_dup = owner.get_entry(&duplicate_aram.entry_id).await.unwrap();
    assert_eq!(archived_dup.status, "archived");
    assert_eq!(
        archived_dup.merged_into.as_deref(),
        Some(aram_g.entry_id.as_str())
    );

    let updated_decision = owner.get_entry(&decision.entry_id).await.unwrap();
    assert!(
        updated_decision
            .body
            .contains(&format!("[[{}|Aram]]", aram_g.entry_id)),
        "body was not rewritten: {}",
        updated_decision.body
    );

    let refreshed_aram = owner.get_entry(&aram_g.entry_id).await.unwrap();
    assert!(
        refreshed_aram
            .backlinks
            .iter()
            .any(|link| link.source_id == decision.entry_id)
    );

    // 4. Search persists across a clean server restart against memory.turso.
    let found = owner.search(&search("Hardware review")).await.unwrap();
    assert_eq!(found.hits.len(), 1);
    assert_eq!(found.hits[0].entry_id, decision.entry_id);

    drop(server.service);
    let restarted = MnemosyneService::from_config(&server.config).await.unwrap();
    let restarted_hits = restarted
        .search(
            Some(OWNER_TOKEN),
            mnemosyne_server::api_types::SearchRequest {
                query: "Hardware review".to_owned(),
                entry_types: Vec::new(),
                is_entity: None,
                include_archived: false,
                as_of_date: None,
                limit: None,
                offset: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(restarted_hits.hits.len(), 1);
    assert_eq!(restarted_hits.hits[0].entry_id.as_str(), decision.entry_id);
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
            "create_entry",
            "get_entry",
            "update_entry",
            "delete_entry",
            "resolve_entity",
            "merge_entities",
            "entity_history",
            "entity_dossier",
            "list_tables",
            "create_table",
            "get_table",
            "alter_table",
            "archive_table",
            "insert_row",
            "get_row",
            "update_row",
            "archive_row",
            "query_tables",
            "put_attachment",
            "get_attachment",
            "capture",
            "list_changesets",
            "get_changeset",
            "resolve_changeset",
            "commit_changeset",
            "reject_changeset",
            "revert_changeset",
            "ingest",
            "ingest_file",
            "transcribe",
            "converse",
            "graph",
            "ingest_jobs",
            "ingest_job",
            "cancel_ingest_job",
            "set_reminder",
            "upcoming_reminders",
            "cancel_reminder",
            "finish_reminder",
            "snooze_reminder",
            "reminder_done",
            "create_trigger",
            "list_triggers",
            "get_trigger",
            "done_trigger",
            "snooze_trigger",
            "dismiss_trigger",
            "get_briefing",
            "ask_world",
            "analyze_world",
            "export_obsidian",
            "export_json",
            "whoami",
            "reminder_settings",
            "list_reminders",
            "admin_overview",
            "administer",
            "provider_models",
            "admin_history",
        ])
    );

    // MCP `create_entry` defaults attribution to `ai-inferred`.
    let sam = call_tool(
        &http,
        base_url,
        3,
        "create_entry",
        json!({
            "entry_type": "person",
            "title": "Sam Karapetyan",
            "aliases": ["Sammy"],
            "fields": { "role": "Staff Engineer" },
            "valid_from": "2025-02-01"
        }),
    )
    .await;
    assert_eq!(sam["attribution"], "ai-inferred");
    let sam_id = sam["entry_id"].as_str().unwrap().to_owned();

    let draft = call_tool(
        &http,
        base_url,
        4,
        "create_entry",
        json!({
            "entry_type": "decision",
            "title": "Use Caddy loopback port",
            "body": format!("Follow up with [[{sam_id}|Sam]] on Caddy."),
            "sources": ["mcp:claude-code/turn-12"]
        }),
    )
    .await;
    let draft_id = draft["entry_id"].as_str().unwrap().to_owned();

    let resolved = call_tool(
        &http,
        base_url,
        5,
        "resolve_entity",
        json!({ "query": "Sammy", "entry_type": "person" }),
    )
    .await;
    assert_eq!(resolved["resolution"], "exact");
    assert_eq!(resolved["entity"]["entry_id"], sam_id);

    let found = call_tool(
        &http,
        base_url,
        6,
        "search",
        json!({ "query": "Caddy loopback" }),
    )
    .await;
    assert_eq!(found["hits"][0]["entry_id"], draft_id);

    let read = call_tool(
        &http,
        base_url,
        7,
        "get_entry",
        json!({ "entry_id": draft_id }),
    )
    .await;
    assert_eq!(read["outgoing_links"][0]["resolved_id"], sam_id);

    let history = call_tool(
        &http,
        base_url,
        8,
        "entity_history",
        json!({ "entry_id": sam_id, "field": "role", "as_of": "2025-06-01" }),
    )
    .await;
    assert_eq!(history["records"][0]["value"], "Staff Engineer");

    let graph = call_tool(&http, base_url, 9, "graph", json!({})).await;
    let node_ids: Vec<&str> = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["id"].as_str().unwrap())
        .collect();
    assert!(node_ids.contains(&sam_id.as_str()), "nodes: {node_ids:?}");

    // Old-shape arguments (`space`) are refused with -32602.
    let with_space = mcp_rpc(
        &http,
        base_url,
        10,
        "tools/call",
        json!({ "name": "get_entry", "arguments": { "space": "home", "entry_id": sam_id } }),
    )
    .await;
    assert_eq!(with_space["error"]["code"], -32602, "{with_space}");

    // Hard-forget over MCP reports dangling incoming links.
    let deleted = call_tool(
        &http,
        base_url,
        11,
        "delete_entry",
        json!({ "entry_id": sam_id, "hard": true }),
    )
    .await;
    assert_eq!(deleted["mode"], "hard_forgotten");
    assert_eq!(deleted["dangling_links_from"], json!([draft_id]));
}
