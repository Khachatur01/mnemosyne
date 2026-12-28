use std::sync::Arc;

use mnemosyne_llm::{ChatModel, ModelRouter, ScriptedChatModel};
use mnemosyne_okf::Document;
use mnemosyne_server::{MnemosyneService, ServerConfig, build_router};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::net::TcpListener;

const OWNER_TOKEN: &str = "mnem_owner_secret_for_export_tests";

struct RunningServer {
    base_url: String,
    _temp_dir: tempfile::TempDir,
}

async fn start_server() -> RunningServer {
    let temp_dir = tempfile::tempdir().unwrap();
    let state = temp_dir.path().join("state");
    let mut config = ServerConfig::in_state_dir(&state);
    config.raw_archive_path = Some(state.join("raw"));
    config.owner_token = Some(OWNER_TOKEN.to_owned());

    let chat = Arc::new(ScriptedChatModel::new(
        "scripted",
        [json!({
            "summary": "Add dinner note",
            "operations": [
                {
                    "op": "create_note",
                    "entry_type": "event",
                    "title": "Dinner note",
                    "body": "Simple dinner note.",
                    "attribution": "stated-by-owner",
                    "quotes": ["Simple dinner"]
                }
            ]
        })
        .to_string()],
    ));
    let router_models = ModelRouter::default().with_chat_model(
        mnemosyne_llm::LlmTask::Capture,
        chat as Arc<dyn ChatModel>,
        true,
    );
    let service = Arc::new(
        MnemosyneService::from_config_with_models(&config, router_models)
            .await
            .unwrap(),
    );
    let router = build_router(service);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    RunningServer {
        base_url: format!("http://{addr}"),
        _temp_dir: temp_dir,
    }
}

async fn mcp_call(http: &Client, base: &str, tool: &str, arguments: Value) -> Value {
    let reply: Value = http
        .post(format!("{base}/mcp"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": tool, "arguments": arguments }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(reply.get("error").is_none(), "`{tool}` failed: {reply}");
    reply["result"]["structuredContent"].clone()
}

#[tokio::test]
async fn obsidian_and_json_export_cover_wikilinks_tables_csv_and_snapshot_over_rest_and_mcp() {
    let server = start_server().await;
    let http = Client::new();
    let base = &server.base_url;

    // 1. Seed identifiable entities, a note linking to an entity, and a relational table.
    let aram: Value = http
        .post(format!("{base}/v1/entries"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "entry_type": "person",
            "title": "Aram Grigoryan",
            "slug": "people/aram-grigoryan",
            "aliases": ["Aram"],
            "fields": { "role": "CTO", "phone": "+374-91-000111" },
            "sources": ["manual:seed"],
            "body": "Lead architect."
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let aram_id = aram["entry_id"].as_str().unwrap().to_owned();

    let decision: Value = http
        .post(format!("{base}/v1/entries"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "entry_type": "decision",
            "title": "Adopt Turso Canonical Store",
            "body": format!("Approved by [[{aram_id}]] and [[{aram_id}|Aram]].\n\nCode stays literal: `[[{aram_id}]]`."),
            "sources": ["meeting:2026-12-28"]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let decision_id = decision["entry_id"].as_str().unwrap().to_owned();

    let archived_note: Value = http
        .post(format!("{base}/v1/entries"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "entry_type": "reference",
            "title": "Old Spec",
            "body": "Superseded."
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let archived_id = archived_note["entry_id"].as_str().unwrap().to_owned();
    let del_resp = http
        .delete(format!("{base}/v1/entries/{archived_id}"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);

    // Table with EntityRef, Money, and Text (containing commas/quotes to exercise RFC-4180 CSV).
    let tbl_resp = http
        .post(format!("{base}/v1/tables"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "slug": "renovation-payments",
            "title": "Renovation Payments",
            "columns": [
                { "name": "payee", "column_type": { "kind": "entity_ref", "target_types": ["person"] }, "required": true },
                { "name": "amount", "column_type": { "kind": "money", "default_currency": "USD" }, "required": true },
                { "name": "note", "column_type": { "kind": "text" }, "required": false }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(tbl_resp.status(), StatusCode::CREATED);

    let row_resp = http
        .post(format!("{base}/v1/tables/renovation-payments/rows"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "cells": {
                "payee": aram_id,
                "amount": { "amount": 1250.5, "currency": "USD" },
                "note": "Phase 1, \"wiring\""
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(row_resp.status(), StatusCode::CREATED);

    // Trigger + ChangeSet for JSON snapshot verification.
    let trig_resp = http
        .post(format!("{base}/v1/triggers"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "title": "Check with Aram",
            "condition": { "kind": "context", "context_kind": "person", "entity_id": aram_id },
            "delivery_mode": "pull_only",
            "context_entity_id": aram_id
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(trig_resp.status(), StatusCode::CREATED);

    let cap_resp = http
        .post(format!("{base}/v1/capture"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "source_kind": "cli",
            "source_reference": "note-1",
            "content": "Simple dinner with team."
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cap_resp.status(), StatusCode::CREATED);

    // 2. REST POST /v1/export/obsidian (empty body accepted).
    let unauth = http
        .post(format!("{base}/v1/export/obsidian"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let obsidian_resp = http
        .post(format!("{base}/v1/export/obsidian"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(obsidian_resp.status(), StatusCode::OK);
    let bundle: Value = obsidian_resp.json().await.unwrap();
    assert_eq!(bundle["entry_count"], 2);
    assert_eq!(bundle["table_count"], 1);

    let files = bundle["files"].as_array().unwrap();
    assert_eq!(files.len(), 3);

    // Check every relative path is safe and matches expected structure.
    for file in files {
        let path = file["relative_path"].as_str().unwrap();
        assert!(!path.starts_with('/'));
        assert!(!path.contains(".."));
        assert!(!path.contains('\\'));
    }

    let aram_file = files
        .iter()
        .find(|f| f["relative_path"] == "entries/people/aram-grigoryan.md")
        .expect("Aram markdown file");
    let aram_md = aram_file["content"].as_str().unwrap();
    let parsed_aram = Document::parse(aram_md).unwrap();
    assert_eq!(parsed_aram.frontmatter.entry_type, "person");
    assert_eq!(
        parsed_aram.frontmatter.title.as_deref(),
        Some("Aram Grigoryan")
    );
    assert_eq!(parsed_aram.frontmatter.status.as_deref(), Some("active"));
    assert_eq!(
        parsed_aram
            .frontmatter
            .extra
            .get("id")
            .and_then(|v| v.as_str()),
        Some(aram_id.as_str())
    );
    assert_eq!(
        parsed_aram
            .frontmatter
            .extra
            .get("attribution")
            .and_then(|v| v.as_str()),
        Some("stated-by-owner")
    );
    assert!(parsed_aram.frontmatter.extra.contains_key("aliases"));
    assert!(parsed_aram.frontmatter.extra.contains_key("fields"));
    assert!(
        parsed_aram.body.contains("## Related Records"),
        "expected related table summary in entity body: {}",
        parsed_aram.body
    );
    assert!(
        parsed_aram.body.contains("Renovation Payments"),
        "{}",
        parsed_aram.body
    );
    assert!(
        parsed_aram.body.contains("1250.5 USD"),
        "{}",
        parsed_aram.body
    );

    let decision_file = files
        .iter()
        .find(|f| f["relative_path"] == "entries/decisions/adopt-turso-canonical-store.md")
        .expect("Decision markdown file");
    let decision_md = decision_file["content"].as_str().unwrap();
    let parsed_decision = Document::parse(decision_md).unwrap();
    assert!(
        parsed_decision
            .body
            .contains("Approved by [[Aram Grigoryan]] and [[Aram Grigoryan|Aram]]."),
        "wikilinks should rewrite to human title: {}",
        parsed_decision.body
    );
    assert!(
        parsed_decision.body.contains(&format!("`[[{aram_id}]]`")),
        "inline code wikilink should stay untouched: {}",
        parsed_decision.body
    );
    assert!(!parsed_decision.body.contains("## Related Records"));

    let csv_file = files
        .iter()
        .find(|f| f["relative_path"] == "tables/renovation-payments.csv")
        .expect("CSV file");
    let csv = csv_file["content"].as_str().unwrap();
    assert!(csv.contains("\r\n"), "CSV must use RFC-4180 CRLF");
    assert!(csv.contains(
        "_row_id,_status,_created_at,_updated_at,_source,payee,amount,amount_currency,note\r\n"
    ));
    assert!(
        csv.contains(&format!("Aram Grigoryan ({aram_id})")),
        "EntityRef CSV cell should include human title and ID: {csv}"
    );
    assert!(
        csv.contains("\"Phase 1, \"\"wiring\"\"\""),
        "RFC-4180 CSV escaping for commas & quotes: {csv}"
    );

    // 3. REST POST /v1/export/json + include_archived check.
    let json_resp = http
        .post(format!("{base}/v1/export/json"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({ "include_archived": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(json_resp.status(), StatusCode::OK);
    let snapshot: Value = json_resp.json().await.unwrap();
    assert_eq!(snapshot["version"], 2);
    assert_eq!(snapshot["entries"].as_array().unwrap().len(), 2);
    assert!(
        snapshot["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["entry_id"] == decision_id)
    );
    assert_eq!(snapshot["table_schemas"].as_array().unwrap().len(), 1);
    assert_eq!(
        snapshot["tables"]["renovation-payments"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(snapshot["triggers"].as_array().unwrap().len(), 1);
    assert_eq!(snapshot["changesets"].as_array().unwrap().len(), 1);

    // With include_archived = true, archived entry appears too.
    let mcp_obsidian = mcp_call(
        &http,
        base,
        "export_obsidian",
        json!({ "include_archived": true }),
    )
    .await;
    assert_eq!(mcp_obsidian["entry_count"], 3);

    let mcp_json = mcp_call(
        &http,
        base,
        "export_json",
        json!({ "include_archived": true }),
    )
    .await;
    assert_eq!(mcp_json["entries"].as_array().unwrap().len(), 3);

    // 4. Exercise MnemosyneRestClient v2 methods & safe write_obsidian_bundle.
    let cli = mnemosyne_cli::MnemosyneRestClient::new(base, OWNER_TOKEN).unwrap();
    let dossier = cli.entity_dossier(&aram_id).await.unwrap();
    assert_eq!(dossier["entry"]["entry_id"], aram_id);
    let tables_list = cli.list_tables(false).await.unwrap();
    assert_eq!(tables_list["tables"].as_array().unwrap().len(), 1);
    let att_meta = cli
        .put_attachment(
            b"receipt-data".to_vec(),
            Some("rcpt.txt"),
            Some("text/plain"),
        )
        .await
        .unwrap();
    let (att_bytes, _) = cli.get_attachment(&att_meta.sha256).await.unwrap();
    assert_eq!(att_bytes, b"receipt-data");
    let bundle_cli = cli.export_obsidian(false).await.unwrap();
    let out_dir = tempfile::tempdir().unwrap();
    let written_paths = mnemosyne_cli::write_obsidian_bundle(out_dir.path(), &bundle_cli).unwrap();
    assert_eq!(written_paths.len(), 3);
    assert!(
        out_dir
            .path()
            .join("entries/people/aram-grigoryan.md")
            .is_file()
    );
    assert!(
        out_dir
            .path()
            .join("tables/renovation-payments.csv")
            .is_file()
    );
    let json_cli = cli.export_json(false).await.unwrap();
    assert_eq!(json_cli["version"], 2);
}
