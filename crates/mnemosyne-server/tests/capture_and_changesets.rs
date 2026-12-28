use std::sync::Arc;

use mnemosyne_llm::{ChatModel, ModelRouter, ScriptedChatModel};
use mnemosyne_server::{MnemosyneService, ServerConfig, build_router};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::net::TcpListener;

const OWNER_TOKEN: &str = "mnem_owner_secret_for_m3_tests";

struct RunningServer {
    base_url: String,
    service: Arc<MnemosyneService>,
    _temp_dir: tempfile::TempDir,
}

async fn start_server_with_chat(chat: Arc<ScriptedChatModel>) -> RunningServer {
    let temp_dir = tempfile::tempdir().unwrap();
    let state = temp_dir.path().join("state");
    let mut config = ServerConfig::in_state_dir(&state);
    config.raw_archive_path = Some(state.join("raw"));
    config.owner_token = Some(OWNER_TOKEN.to_owned());

    let chat_dyn: Arc<dyn ChatModel> = chat;
    let router_models =
        ModelRouter::default().with_chat_model(mnemosyne_llm::LlmTask::Capture, chat_dyn, true);
    let service = Arc::new(
        MnemosyneService::from_config_with_models(&config, router_models)
            .await
            .unwrap(),
    );
    let router = build_router(service.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    RunningServer {
        base_url: format!("http://{addr}"),
        service,
        _temp_dir: temp_dir,
    }
}

async fn seed_two_arams_and_tables(http: &Client, base: &str) -> (String, String) {
    let aram_atg: Value = http
        .post(format!("{base}/v1/entries"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "entry_type": "person",
            "title": "Aram Grigoryan",
            "aliases": ["Aram"],
            "fields": { "role": "CTO" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let aram_atg_id = aram_atg["entry_id"].as_str().unwrap().to_owned();

    let aram_elec: Value = http
        .post(format!("{base}/v1/entries"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "entry_type": "person",
            "title": "Aram Petrosyan",
            "aliases": ["Aram"],
            "fields": { "role": "Electrician" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let aram_elec_id = aram_elec["entry_id"].as_str().unwrap().to_owned();

    let atg: Value = http
        .post(format!("{base}/v1/entries"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({ "entry_type": "organization", "title": "ATG" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let atg_id = atg["entry_id"].as_str().unwrap().to_owned();

    for schema in [
        json!({
            "slug": "org-memberships",
            "title": "Org Memberships",
            "columns": [
                { "name": "person_id", "column_type": { "kind": "entity_ref", "target_types": ["person"] }, "required": true },
                { "name": "org_id", "column_type": { "kind": "entity_ref", "target_types": ["organization"] }, "required": true },
                { "name": "role", "column_type": { "kind": "text" }, "required": true }
            ]
        }),
        json!({
            "slug": "salary-history",
            "title": "Salary History",
            "sensitive": true,
            "review_policy": "pending_review",
            "columns": [
                { "name": "person_id", "column_type": { "kind": "entity_ref", "target_types": ["person"] }, "required": true },
                { "name": "amount", "column_type": { "kind": "money", "default_currency": "USD" }, "required": true },
                { "name": "valid_from", "column_type": { "kind": "date" }, "required": true }
            ]
        }),
        json!({
            "slug": "renovation-payments",
            "title": "Renovation Payments",
            "review_policy": "auto_apply",
            "columns": [
                { "name": "vendor", "column_type": { "kind": "text" }, "required": true },
                { "name": "amount", "column_type": { "kind": "money", "default_currency": "USD" }, "required": true },
                { "name": "paid_on", "column_type": { "kind": "date" }, "required": true }
            ]
        }),
    ] {
        let resp = http
            .post(format!("{base}/v1/tables"))
            .bearer_auth(OWNER_TOKEN)
            .json(&schema)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED, "schema={schema}");
    }

    let mem_resp = http
        .post(format!("{base}/v1/tables/org-memberships/rows"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "cells": {
                "person_id": aram_atg_id,
                "org_id": atg_id,
                "role": "CTO"
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(mem_resp.status(), StatusCode::CREATED);

    (aram_atg_id, aram_elec_id)
}

async fn mcp_call(http: &Client, base: &str, id: i64, name: &str, arguments: Value) -> Value {
    let reply = http
        .post(format!("{base}/mcp"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    let body: Value = reply.json().await.unwrap();
    assert!(body.get("error").is_none(), "`{name}` failed: {body}");
    body["result"]["structuredContent"].clone()
}

#[tokio::test]
async fn m3_disambiguation_with_context_and_clarification_resolve_commit() {
    // Response 1: capture WITH "ATG" context.
    let with_atg_llm = json!({
        "summary": "Aram (ATG) raise to $120k",
        "operations": [
            {
                "op": "insert_row",
                "table": "salary-history",
                "cells": {
                    "person_id": "Aram",
                    "amount": 120000,
                    "valid_from": "2026-01-01"
                },
                "context_hints": ["ATG"],
                "quotes": ["Aram at ATG got a raise to $120k effective 2026-01-01"]
            },
            {
                "op": "create_note",
                "entry_type": "decision",
                "title": "Aram promotion comp",
                "body": "Raised [[Aram]] salary to $120k at ATG.",
                "entity_mentions": [{
                    "mention": "Aram",
                    "expected_type": "person",
                    "context_hints": ["ATG"]
                }],
                "quotes": ["Aram at ATG got a raise to $120k effective 2026-01-01"]
            }
        ]
    })
    .to_string();

    // Response 2: capture WITHOUT "ATG" context -> ambiguous!
    let without_atg_llm = json!({
        "summary": "Aram bonus $5k",
        "operations": [
            {
                "op": "insert_row",
                "table": "salary-history",
                "cells": {
                    "person_id": "Aram",
                    "amount": 5000,
                    "valid_from": "2026-06-01"
                },
                "quotes": ["Aram got a $5k bonus on 2026-06-01"]
            },
            {
                "op": "create_note",
                "entry_type": "event",
                "title": "Aram Q2 bonus",
                "body": "Paid [[Aram]] a $5k bonus.",
                "entity_mentions": ["Aram"],
                "quotes": ["Aram got a $5k bonus on 2026-06-01"]
            }
        ]
    })
    .to_string();

    let chat = Arc::new(ScriptedChatModel::new(
        "scripted/capture",
        [with_atg_llm, without_atg_llm],
    ));
    let server = start_server_with_chat(chat).await;
    let http = Client::new();
    let base = &server.base_url;
    let (aram_atg_id, aram_elec_id) = seed_two_arams_and_tables(&http, base).await;

    // 1. Capture WITH "ATG" resolves unambiguously to Aram #1 and bundles InsertRow + CreateNote.
    let cap_with_atg = http
        .post(format!("{base}/v1/capture"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "source_kind": "cli",
            "source_reference": "msg-1",
            "content": "Aram at ATG got a raise to $120k effective 2026-01-01"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cap_with_atg.status(), StatusCode::CREATED);
    let cs1: Value = cap_with_atg.json().await.unwrap();
    assert_eq!(cs1["status"], "pending_review");
    assert!(cs1["clarifications"].as_array().unwrap().is_empty());
    assert_eq!(cs1["operations"][0]["cells"]["person_id"], aram_atg_id);
    assert_eq!(cs1["operations"][1]["links"], json!([aram_atg_id]));
    let cs1_id = cs1["id"].as_str().unwrap().to_owned();

    // Commit changeset 1 atomically.
    let committed_1: Value = http
        .post(format!("{base}/v1/changesets/{cs1_id}/commit"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(committed_1["status"], "applied");

    let dossier_1: Value = http
        .get(format!("{base}/v1/entities/{aram_atg_id}/dossier"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dossier_1["backlinked_notes"].as_array().unwrap().len(), 1);
    assert_eq!(
        dossier_1["table_slices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["table"]["slug"] == "salary-history")
            .unwrap()["rows"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 2. Capture WITHOUT "ATG" returns NeedsClarification listing both Arams.
    let cap_no_atg = http
        .post(format!("{base}/v1/capture"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "source_kind": "cli",
            "source_reference": "msg-2",
            "content": "Aram got a $5k bonus on 2026-06-01"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cap_no_atg.status(), StatusCode::CREATED);
    let cs2: Value = cap_no_atg.json().await.unwrap();
    assert_eq!(cs2["status"], "needs_clarification");
    let questions = cs2["clarifications"].as_array().unwrap();
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0]["kind"]["kind"], "ambiguous_entity");
    let candidate_ids: Vec<&str> = questions[0]["kind"]["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["entry_id"].as_str().unwrap())
        .collect();
    assert!(candidate_ids.contains(&aram_atg_id.as_str()));
    assert!(candidate_ids.contains(&aram_elec_id.as_str()));
    let cs2_id = cs2["id"].as_str().unwrap().to_owned();
    let q_id = questions[0]["question_id"].as_str().unwrap().to_owned();

    // Cannot commit while NeedsClarification -> 409 Conflict.
    let premature_commit = http
        .post(format!("{base}/v1/changesets/{cs2_id}/commit"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(premature_commit.status(), StatusCode::CONFLICT);

    // Resolve clarification selecting Aram #1.
    let resolved: Value = http
        .post(format!("{base}/v1/changesets/{cs2_id}/resolve"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "answers": [{
                "question_id": q_id,
                "answer": { "kind": "select_entity", "entry_id": aram_atg_id }
            }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resolved["status"], "pending_review");

    // Commit writes both InsertRow and CreateNote in one SQLite transaction.
    let committed_2: Value = http
        .post(format!("{base}/v1/changesets/{cs2_id}/commit"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(committed_2["status"], "applied");
    assert_eq!(
        committed_2["undo_log"]["records"].as_array().unwrap().len(),
        2
    );

    let dossier_after: Value = http
        .get(format!("{base}/v1/entities/{aram_atg_id}/dossier"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        dossier_after["backlinked_notes"].as_array().unwrap().len(),
        2
    );
    assert_eq!(
        dossier_after["table_slices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["table"]["slug"] == "salary-history")
            .unwrap()["rows"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn m3_intra_bundle_temp_ref_and_auto_apply_revert_conflict_and_mcp_end_to_end() {
    // 1. Intra-bundle $temp_ref: CreateEntity($new_person_1) + InsertRow + CreateNote.
    let temp_ref_llm = json!({
        "summary": "Hired Elena",
        "operations": [
            {
                "op": "create_entity",
                "temp_ref": "$new_person_1",
                "entry_type": "person",
                "title": "Elena Markosyan",
                "body": "Senior Systems Engineer.",
                "fields": { "role": "Systems Engineer" },
                "quotes": ["Hired Elena Markosyan at $115k starting 2026-04-01"]
            },
            {
                "op": "insert_row",
                "table": "salary-history",
                "cells": {
                    "person_id": "$new_person_1",
                    "amount": 115000,
                    "valid_from": "2026-04-01"
                },
                "quotes": ["Hired Elena Markosyan at $115k starting 2026-04-01"]
            },
            {
                "op": "create_note",
                "entry_type": "decision",
                "title": "Elena offer",
                "body": "Extended offer to [[$new_person_1|Elena Markosyan]].",
                "entity_mentions": ["$new_person_1"],
                "quotes": ["Hired Elena Markosyan at $115k starting 2026-04-01"]
            }
        ]
    })
    .to_string();

    // 2. Auto-apply capture #1 (renovation-payments, owner-direct).
    let auto_apply_llm_1 = json!({
        "summary": "Paid Spark Electric $450",
        "operations": [{
            "op": "insert_row",
            "table": "renovation-payments",
            "cells": {
                "vendor": "Spark Electric",
                "amount": 450,
                "paid_on": "2026-05-01"
            },
            "quotes": ["Paid Spark Electric $450 on 2026-05-01"]
        }]
    })
    .to_string();

    // 3. Auto-apply capture #2 (renovation-payments, owner-direct -> modified -> 409 on revert).
    let auto_apply_llm_2 = json!({
        "summary": "Paid PipeWorks $800",
        "operations": [{
            "op": "insert_row",
            "table": "renovation-payments",
            "cells": {
                "vendor": "PipeWorks",
                "amount": 800,
                "paid_on": "2026-05-02"
            },
            "quotes": ["Paid PipeWorks $800 on 2026-05-02"]
        }]
    })
    .to_string();

    // 4. Non-owner-direct source on auto_apply table -> stays pending_review, then rejected over MCP.
    let passive_llm = json!({
        "summary": "Bank SMS $99",
        "operations": [{
            "op": "insert_row",
            "table": "renovation-payments",
            "cells": {
                "vendor": "Hardware Depot",
                "amount": 99,
                "paid_on": "2026-05-03"
            },
            "quotes": ["Card charge $99 at Hardware Depot on 2026-05-03"]
        }]
    })
    .to_string();

    // 5. Fabricated quote (must be rejected with 400 Bad Request).
    let bad_quote_llm = json!({
        "summary": "Fabricated",
        "operations": [{
            "op": "create_note",
            "entry_type": "decision",
            "title": "Fake",
            "body": "Hallucinated.",
            "quotes": ["this exact quote is not in the source"]
        }]
    })
    .to_string();

    let chat = Arc::new(ScriptedChatModel::new(
        "scripted/capture",
        [
            temp_ref_llm,
            auto_apply_llm_1,
            auto_apply_llm_2,
            passive_llm,
            bad_quote_llm,
        ],
    ));
    let server = start_server_with_chat(chat.clone()).await;
    let http = Client::new();
    let base = &server.base_url;
    let _ = seed_two_arams_and_tables(&http, base).await;

    // Secret scan rejects BEFORE LLM is even called.
    let secret_resp = http
        .post(format!("{base}/v1/capture"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "source_kind": "cli",
            "source_reference": "sec-1",
            "content": "Save token ghp_abcdefghijklmnopqrstuvwxyz0123456789"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(secret_resp.status(), StatusCode::BAD_REQUEST);
    assert!(chat.requests().is_empty(), "LLM must not see raw secrets");

    // 1. Intra-bundle $temp_ref via REST.
    let temp_cs: Value = http
        .post(format!("{base}/v1/capture"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "source_kind": "cli",
            "source_reference": "hire-elena",
            "content": "Hired Elena Markosyan at $115k starting 2026-04-01"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(temp_cs["status"], "pending_review");
    let temp_cs_id = temp_cs["id"].as_str().unwrap().to_owned();

    let temp_committed: Value = http
        .post(format!("{base}/v1/changesets/{temp_cs_id}/commit"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(temp_committed["status"], "applied");
    let elena_id = temp_committed["undo_log"]["records"][0]["after"]["entry_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(elena_id.starts_with("ent_"));
    let elena_dossier: Value = http
        .get(format!("{base}/v1/entities/{elena_id}/dossier"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        elena_dossier["table_slices"][0]["rows"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        elena_dossier["backlinked_notes"][0]["entry"]["body"]
            .as_str()
            .unwrap()
            .contains(&format!("[[{elena_id}|Elena Markosyan]]"))
    );

    // 2. auto_apply capture commits immediately -> revert restores exact prior DB state.
    let auto_cs1: Value = http
        .post(format!("{base}/v1/capture"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "source_kind": "cli",
            "source_reference": "pay-1",
            "content": "Paid Spark Electric $450 on 2026-05-01"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(auto_cs1["status"], "applied");
    let auto_cs1_id = auto_cs1["id"].as_str().unwrap().to_owned();
    let row_1_id = auto_cs1["undo_log"]["records"][0]["after"]["row_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let row_exists = http
        .get(format!(
            "{base}/v1/tables/renovation-payments/rows/{row_1_id}"
        ))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(row_exists.status(), StatusCode::OK);

    let reverted_1: Value = http
        .post(format!("{base}/v1/changesets/{auto_cs1_id}/revert"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reverted_1["status"], "reverted");

    let row_gone = http
        .get(format!(
            "{base}/v1/tables/renovation-payments/rows/{row_1_id}"
        ))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(row_gone.status(), StatusCode::NOT_FOUND);

    // 3. auto_apply capture #2 -> modify row after apply -> revert returns 409 Conflict!
    let auto_cs2: Value = http
        .post(format!("{base}/v1/capture"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "source_kind": "telegram",
            "source_reference": "pay-2",
            "content": "Paid PipeWorks $800 on 2026-05-02"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(auto_cs2["status"], "applied");
    let auto_cs2_id = auto_cs2["id"].as_str().unwrap().to_owned();
    let row_2_id = auto_cs2["undo_log"]["records"][0]["after"]["row_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let patch_resp = http
        .patch(format!(
            "{base}/v1/tables/renovation-payments/rows/{row_2_id}"
        ))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({ "cells": { "amount": 850 } }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_resp.status(), StatusCode::OK);

    let revert_conflict = http
        .post(format!("{base}/v1/changesets/{auto_cs2_id}/revert"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(revert_conflict.status(), StatusCode::CONFLICT);

    // 4. MCP end-to-end: passive capture -> list_changesets -> get_changeset -> reject_changeset.
    let passive_cs = mcp_call(
        &http,
        base,
        1,
        "capture",
        json!({
            "source_kind": "bank-sms",
            "source_reference": "sms-9",
            "content": "Card charge $99 at Hardware Depot on 2026-05-03"
        }),
    )
    .await;
    assert_eq!(passive_cs["status"], "pending_review");
    let passive_id = passive_cs["id"].as_str().unwrap().to_owned();

    let listed = mcp_call(
        &http,
        base,
        2,
        "list_changesets",
        json!({ "status": "pending_review" }),
    )
    .await;
    assert_eq!(listed["changesets"][0]["id"], passive_id);

    let fetched = mcp_call(
        &http,
        base,
        3,
        "get_changeset",
        json!({ "changeset_id": passive_id }),
    )
    .await;
    assert_eq!(fetched["id"], passive_id);

    let rejected = mcp_call(
        &http,
        base,
        4,
        "reject_changeset",
        json!({ "changeset_id": passive_id, "reason": "duplicate bank alert" }),
    )
    .await;
    assert_eq!(rejected["status"], "rejected");

    // 5. Fabricated quote is rejected with 400 Bad Request.
    let bad_quote_resp = http
        .post(format!("{base}/v1/capture"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "source_kind": "cli",
            "source_reference": "bad-quote",
            "content": "We met on Tuesday."
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_quote_resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn mcp_resolve_commit_edited_ops_and_revert_end_to_end() {
    let missing_date_llm = json!({
        "summary": "Aram salary update",
        "operations": [{
            "op": "insert_row",
            "table": "salary-history",
            "cells": {
                "person_id": "Aram",
                "amount": 135000
            },
            "context_hints": ["ATG"],
            "quotes": ["Aram at ATG now earns $135k"]
        }]
    })
    .to_string();

    let chat = Arc::new(ScriptedChatModel::new(
        "scripted/mcp-capture",
        [missing_date_llm],
    ));
    let server = start_server_with_chat(chat).await;
    let http = Client::new();
    let base = &server.base_url;
    let (aram_atg_id, _) = seed_two_arams_and_tables(&http, base).await;

    let cs = mcp_call(
        &http,
        base,
        1,
        "capture",
        json!({
            "source_reference": "mcp-1",
            "content": "Aram at ATG now earns $135k"
        }),
    )
    .await;
    assert_eq!(cs["status"], "needs_clarification");
    let cs_id = cs["id"].as_str().unwrap().to_owned();
    let q_id = cs["clarifications"][0]["question_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let resolved = mcp_call(
        &http,
        base,
        2,
        "resolve_changeset",
        json!({
            "changeset_id": cs_id,
            "answers": [{
                "question_id": q_id,
                "answer": { "kind": "provide_field", "value": "2026-07-01" }
            }]
        }),
    )
    .await;
    assert_eq!(resolved["status"], "pending_review");

    // Commit with edited_operations (adjust amount from 135000 to 140000).
    let committed = mcp_call(
        &http,
        base,
        3,
        "commit_changeset",
        json!({
            "changeset_id": cs_id,
            "edited_operations": [{
                "op": "insert_row",
                "table": "salary-history",
                "cells": {
                    "person_id": aram_atg_id,
                    "amount": 140000,
                    "valid_from": "2026-07-01"
                }
            }]
        }),
    )
    .await;
    assert_eq!(committed["status"], "applied");
    let row_id = committed["undo_log"]["records"][0]["after"]["row_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let row = mcp_call(
        &http,
        base,
        4,
        "get_row",
        json!({ "slug": "salary-history", "row_id": row_id }),
    )
    .await;
    assert_eq!(row["cells"]["amount"]["amount"], 140000.0);

    let reverted = mcp_call(
        &http,
        base,
        5,
        "revert_changeset",
        json!({ "changeset_id": cs_id }),
    )
    .await;
    assert_eq!(reverted["status"], "reverted");
}

#[tokio::test]
async fn sensitive_capture_and_sensitive_entry_skip_untrusted_embedder() {
    struct RecordingEmbedder(Arc<std::sync::Mutex<Vec<String>>>);

    impl mnemosyne_llm::EmbeddingModel for RecordingEmbedder {
        fn describe(&self) -> String {
            "recording".to_owned()
        }

        fn embed_batch<'a>(
            &'a self,
            texts: &'a [String],
        ) -> mnemosyne_llm::LlmFuture<'a, Vec<Vec<f32>>> {
            Box::pin(async move {
                self.0.lock().unwrap().extend(texts.iter().cloned());
                Ok(texts.iter().map(|_| vec![1.0, 0.0]).collect())
            })
        }
    }

    let temp_dir = tempfile::tempdir().unwrap();
    let state = temp_dir.path().join("state");
    let mut config = ServerConfig::in_state_dir(&state);
    config.raw_archive_path = Some(state.join("raw"));
    config.owner_token = Some(OWNER_TOKEN.to_owned());

    let embedded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let chat = Arc::new(ScriptedChatModel::new("trusted", []));
    chat.push_answer(
        json!({
            "summary": "Sensitive note",
            "operations": [{
                "op": "create_note",
                "entry_type": "event",
                "title": "Confidential Appointment",
                "body": "Private clinic appointment.",
                "attribution": "stated-by-owner",
                "quotes": ["Private clinic"]
            }]
        })
        .to_string(),
    );
    let router = ModelRouter::default()
        .with_chat_model(mnemosyne_llm::LlmTask::Capture, chat, true)
        .with_embedder(Arc::new(RecordingEmbedder(embedded.clone())), false);
    let service = Arc::new(
        MnemosyneService::from_config_with_models(&config, router)
            .await
            .unwrap(),
    );
    let app = build_router(service);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let base = format!("http://{addr}");
    let http = Client::new();

    // Direct sensitive entry does not send text to untrusted embedder.
    let resp = http
        .post(format!("{base}/v1/entries"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "entry_type": "person",
            "title": "Hidden Person",
            "sensitive": true,
            "body": "Top secret detail"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    assert!(embedded.lock().unwrap().is_empty());

    // Capture with `sensitive: true` marks created note sensitive and skips untrusted embedder on commit.
    let cs: Value = http
        .post(format!("{base}/v1/capture"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "source_kind": "cli",
            "source_reference": "sens-1",
            "content": "Private clinic tomorrow.",
            "sensitive": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cs["operations"][0]["sensitive"], true);
    let cs_id = cs["id"].as_str().unwrap();
    let commit = http
        .post(format!("{base}/v1/changesets/{cs_id}/commit"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(commit.status(), StatusCode::OK);
    assert!(embedded.lock().unwrap().is_empty());
}

#[tokio::test]
async fn transcribe_respects_sensitive_flag_and_allow_sensitive() {
    let temp_dir = tempfile::tempdir().unwrap();
    let state = temp_dir.path().join("state");
    let mut config = ServerConfig::in_state_dir(&state);
    config.owner_token = Some(OWNER_TOKEN.to_owned());

    let untrusted = Arc::new(mnemosyne_llm::ScriptedTranscriber::default());
    untrusted.push_transcript("normal audio");
    let trusted = Arc::new(mnemosyne_llm::ScriptedTranscriber::default());
    trusted.push_transcript("sensitive audio");
    let router = ModelRouter::default().with_transcribe_route([
        (
            untrusted as Arc<dyn mnemosyne_llm::TranscriptionModel>,
            false,
        ),
        (trusted as Arc<dyn mnemosyne_llm::TranscriptionModel>, true),
    ]);
    let service = Arc::new(
        MnemosyneService::from_config_with_models(&config, router)
            .await
            .unwrap(),
    );
    let app = build_router(service);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let base = format!("http://{addr}");
    let http = Client::new();

    let normal: Value = http
        .post(format!("{base}/v1/transcribe?file_name=note.ogg"))
        .bearer_auth(OWNER_TOKEN)
        .header("content-type", "audio/ogg")
        .body(b"OggS fake".to_vec())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(normal["text"], "normal audio");

    let sensitive: Value = http
        .post(format!(
            "{base}/v1/transcribe?file_name=note.ogg&sensitive=true"
        ))
        .bearer_auth(OWNER_TOKEN)
        .header("content-type", "audio/ogg")
        .body(b"OggS fake".to_vec())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sensitive["text"], "sensitive audio");
}

#[tokio::test]
async fn multipart_bulk_capture_creates_changesets_and_never_auto_applies() {
    let part1_llm = json!({
        "summary": "Tile selection decision",
        "operations": [{
            "op": "create_note",
            "entry_type": "decision",
            "title": "Kitchen tile choice",
            "body": "Selected matte porcelain tiles for the kitchen floor.",
            "attribution": "stated-by-owner",
            "quotes": ["Selected matte porcelain tiles for the kitchen floor"]
        }]
    })
    .to_string();

    // Part 2 is boilerplate: 0 operations extracted; should not fail or emit an empty ChangeSet.
    let part2_llm = json!({
        "summary": "Nothing to capture",
        "operations": []
    })
    .to_string();

    // Part 3 writes to an auto_apply table from an owner-direct source (`web`);
    // bulk capture must still force `pending_review` (`auto_apply_hint: Some(false)`).
    let part3_llm = json!({
        "summary": "Paid tile supplier",
        "operations": [{
            "op": "insert_row",
            "table": "renovation-payments",
            "cells": {
                "vendor": "TileWorks",
                "amount": 1850,
                "paid_on": "2026-08-12"
            },
            "quotes": ["Paid TileWorks $1850 on 2026-08-12 for kitchen tiles"]
        }]
    })
    .to_string();

    // Second job submitted via POST /v1/capture/batch (single part).
    let batch_post_llm = json!({
        "summary": "Painter scheduled",
        "operations": [{
            "op": "create_note",
            "entry_type": "event",
            "title": "Painter arrival",
            "body": "Painter starts Monday morning.",
            "attribution": "stated-by-owner",
            "quotes": ["Painter starts Monday morning."]
        }]
    })
    .to_string();

    let chat = Arc::new(ScriptedChatModel::new(
        "scripted/bulk-capture",
        [part1_llm, part2_llm, part3_llm, batch_post_llm],
    ));
    let server = start_server_with_chat(chat).await;
    let http = Client::new();
    let base = &server.base_url;
    let _ = seed_two_arams_and_tables(&http, base).await;

    // Lower `max_part_chars` via admin API so our short Markdown file splits into 3 parts.
    let admin_resp = http
        .post(format!("{base}/v1/admin/actions"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "action": "update_capture",
            "settings": { "max_part_chars": 110 }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(admin_resp.status(), StatusCode::OK);

    let markdown_doc = concat!(
        "# Kitchen Renovation Log\n\n",
        "Selected matte porcelain tiles for the kitchen floor after reviewing samples.\n\n",
        "---- Table of Contents / Boilerplate Footer / End of Section ----\n\n",
        "Paid TileWorks $1850 on 2026-08-12 for kitchen tiles delivery and grout."
    );

    // 1. Queue multi-part Markdown file via POST /v1/capture/file.
    let file_resp = http
        .post(format!(
            "{base}/v1/capture/file?file_name=renovation-log.md&source_kind=web"
        ))
        .bearer_auth(OWNER_TOKEN)
        .header("content-type", "text/markdown")
        .body(markdown_doc.as_bytes().to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(file_resp.status(), StatusCode::ACCEPTED);
    let file_body: Value = file_resp.json().await.unwrap();
    let file_job_id = file_body["job"]["job_id"].as_str().unwrap().to_owned();
    assert_eq!(file_body["job"]["parts_total"], 3);

    // 2. Queue single-part note via POST /v1/capture/batch.
    let batch_resp = http
        .post(format!("{base}/v1/capture/batch"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "source_kind": "note",
            "source_reference": "schedule-memo",
            "format": "markdown",
            "content": "Painter starts Monday morning."
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(batch_resp.status(), StatusCode::ACCEPTED);
    let batch_body: Value = batch_resp.json().await.unwrap();
    let note_job_id = batch_body["job_id"].as_str().unwrap().to_owned();

    // 3. Process queued jobs.
    let processed = server.service.process_capture_queue().await.unwrap();
    assert_eq!(processed, 2);

    // 4. Inspect finished file job.
    let job_1: Value = http
        .get(format!("{base}/v1/capture/jobs/{file_job_id}"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(job_1["state"], "done", "job_1={job_1}");
    assert_eq!(job_1["parts_done"], 3);
    assert_eq!(job_1["parts_total"], 3);
    let cs_ids_1 = job_1["report"]["changeset_ids"].as_array().unwrap();
    assert_eq!(cs_ids_1.len(), 2, "only non-empty parts create ChangeSets");
    assert_eq!(job_1["report"]["operations_total"], 2);

    let job_2: Value = http
        .get(format!("{base}/v1/capture/jobs/{note_job_id}"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(job_2["state"], "done");
    assert_eq!(job_2["parts_done"], 1);
    assert_eq!(job_2["parts_total"], 1);
    let cs_ids_2 = job_2["report"]["changeset_ids"].as_array().unwrap();
    assert_eq!(cs_ids_2.len(), 1);

    // 5. Verify GET /v1/changesets returns all extracted ChangeSets and none were auto-applied.
    let cs_list: Value = http
        .get(format!("{base}/v1/changesets"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let changesets = cs_list["changesets"].as_array().unwrap();
    assert_eq!(changesets.len(), 3);
    for cs_id_val in cs_ids_1.iter().chain(cs_ids_2.iter()) {
        let cs_id = cs_id_val.as_str().unwrap();
        let found = changesets
            .iter()
            .find(|cs| cs["id"] == cs_id)
            .expect("changeset listed in /v1/changesets");
        assert_eq!(found["status"], "pending_review");
    }
    assert!(
        changesets
            .iter()
            .any(|cs| cs["source_reference"] == "renovation-log.md#part-1/3")
    );
    assert!(
        changesets
            .iter()
            .any(|cs| cs["source_reference"] == "renovation-log.md#part-3/3")
    );
    assert!(
        changesets
            .iter()
            .any(|cs| cs["source_reference"] == "schedule-memo")
    );
}

#[tokio::test]
async fn capture_job_retry_resumes_from_completed_parts_and_rejects_done() {
    let part1_llm = json!({
        "summary": "Part 1 decision",
        "operations": [{
            "op": "create_note",
            "entry_type": "decision",
            "title": "Use cedar siding",
            "body": "Decided on cedar siding for the garage.",
            "attribution": "stated-by-owner",
            "quotes": ["Decided on cedar siding for the garage."]
        }]
    })
    .to_string();

    let part2_llm = json!({
        "summary": "Part 2 event",
        "operations": [{
            "op": "create_note",
            "entry_type": "event",
            "title": "Cedar delivery",
            "body": "Cedar siding arrives next Thursday.",
            "attribution": "stated-by-owner",
            "quotes": ["Cedar siding arrives next Thursday."]
        }]
    })
    .to_string();

    // Only script part 1 initially; part 2 will fail when ScriptedChatModel runs out of answers.
    let chat = Arc::new(ScriptedChatModel::new(
        "scripted/retry-capture",
        [part1_llm],
    ));
    let server = start_server_with_chat(chat.clone()).await;
    let http = Client::new();
    let base = &server.base_url;

    let admin_resp = http
        .post(format!("{base}/v1/admin/actions"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "action": "update_capture",
            "settings": { "max_part_chars": 60 }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(admin_resp.status(), StatusCode::OK);

    let queued: Value = http
        .post(format!("{base}/v1/capture/batch"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "source_kind": "note",
            "source_reference": "siding-plan.md",
            "format": "markdown",
            "content": "Decided on cedar siding for the garage.\n\nCedar siding arrives next Thursday."
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let job_id = queued["job_id"].as_str().unwrap().to_owned();
    assert_eq!(queued["parts_total"], 2);
    assert_eq!(queued["retryable"], false);

    // Part 1 succeeds, part 2 fails.
    assert_eq!(server.service.process_capture_queue().await.unwrap(), 1);

    let failed: Value = http
        .get(format!("{base}/v1/capture/jobs/{job_id}"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(failed["state"], "failed", "failed={failed}");
    assert_eq!(failed["parts_done"], 1);
    assert_eq!(failed["parts_total"], 2);
    assert_eq!(failed["retryable"], true);
    assert!(failed["error"].as_str().is_some());
    assert_eq!(
        failed["report"]["changeset_ids"].as_array().unwrap().len(),
        1
    );

    // Fix model by pushing part 2's response, then retry.
    chat.push_answer(part2_llm);
    let retry_resp = http
        .post(format!("{base}/v1/capture/jobs/{job_id}/retry"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(retry_resp.status(), StatusCode::OK);
    let retried: Value = retry_resp.json().await.unwrap();
    assert_eq!(retried["state"], "queued");
    assert_eq!(retried["parts_done"], 1);
    assert_eq!(retried["parts_total"], 2);
    assert_eq!(retried["retryable"], false);
    assert!(retried["error"].is_null());

    assert_eq!(server.service.process_capture_queue().await.unwrap(), 1);

    let done: Value = http
        .get(format!("{base}/v1/capture/jobs/{job_id}"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(done["state"], "done", "done={done}");
    assert_eq!(done["parts_done"], 2);
    assert_eq!(done["parts_total"], 2);
    assert_eq!(done["retryable"], false);
    assert!(done["error"].is_null());
    assert_eq!(done["report"]["changeset_ids"].as_array().unwrap().len(), 2);

    // Only 2 ChangeSets exist: part 1 was NOT duplicated on retry.
    let cs_list: Value = http
        .get(format!("{base}/v1/changesets"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let changesets = cs_list["changesets"].as_array().unwrap();
    assert_eq!(changesets.len(), 2, "changesets={changesets:?}");
    assert!(
        changesets
            .iter()
            .any(|cs| cs["source_reference"] == "siding-plan.md#part-1/2")
    );
    assert!(
        changesets
            .iter()
            .any(|cs| cs["source_reference"] == "siding-plan.md#part-2/2")
    );

    // Retrying a `done` job returns 409 Conflict.
    let conflict = http
        .post(format!("{base}/v1/capture/jobs/{job_id}/retry"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn capture_job_cancel_and_mcp_retry_work_identically() {
    let chat = Arc::new(ScriptedChatModel::new("scripted/mcp-retry", []));
    let server = start_server_with_chat(chat.clone()).await;
    let http = Client::new();
    let base = &server.base_url;

    // 1. Failed on part 1 -> retry via MCP `retry_capture_job`.
    let queued = mcp_call(
        &http,
        base,
        1,
        "capture_batch",
        json!({
            "source_reference": "mcp-retry-1.md",
            "content": "Roof inspection passed on Monday."
        }),
    )
    .await;
    let job1_id = queued["job_id"].as_str().unwrap().to_owned();
    assert_eq!(server.service.process_capture_queue().await.unwrap(), 1);

    let failed = mcp_call(&http, base, 2, "capture_job", json!({ "job_id": job1_id })).await;
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["parts_done"], 0);
    assert_eq!(failed["retryable"], true);

    chat.push_answer(
        json!({
            "summary": "Roof inspection passed",
            "operations": [{
                "op": "create_note",
                "entry_type": "event",
                "title": "Roof inspection passed",
                "body": "Roof inspection passed on Monday.",
                "attribution": "stated-by-owner",
                "quotes": ["Roof inspection passed on Monday."]
            }]
        })
        .to_string(),
    );

    let retried = mcp_call(
        &http,
        base,
        3,
        "retry_capture_job",
        json!({ "job_id": job1_id }),
    )
    .await;
    assert_eq!(retried["state"], "queued");
    assert_eq!(retried["retryable"], false);

    assert_eq!(server.service.process_capture_queue().await.unwrap(), 1);
    let done1 = mcp_call(&http, base, 4, "capture_job", json!({ "job_id": job1_id })).await;
    assert_eq!(done1["state"], "done");
    assert_eq!(done1["parts_done"], 1);
    assert_eq!(done1["parts_total"], 1);
    assert_eq!(done1["retryable"], false);

    // 2. Cancelled queued job keeps payload (`retryable == true`) and succeeds on MCP retry.
    let queued2 = mcp_call(
        &http,
        base,
        5,
        "capture_batch",
        json!({
            "source_reference": "mcp-cancel-retry.md",
            "content": "Plumbing rough-in approved Tuesday."
        }),
    )
    .await;
    let job2_id = queued2["job_id"].as_str().unwrap().to_owned();
    let cancelled = mcp_call(
        &http,
        base,
        6,
        "cancel_capture_job",
        json!({ "job_id": job2_id }),
    )
    .await;
    assert_eq!(cancelled["state"], "cancelled");
    assert_eq!(cancelled["retryable"], true);

    chat.push_answer(
        json!({
            "summary": "Plumbing approved",
            "operations": [{
                "op": "create_note",
                "entry_type": "event",
                "title": "Plumbing approved",
                "body": "Plumbing rough-in approved Tuesday.",
                "attribution": "stated-by-owner",
                "quotes": ["Plumbing rough-in approved Tuesday."]
            }]
        })
        .to_string(),
    );

    let retried2 = mcp_call(
        &http,
        base,
        7,
        "retry_capture_job",
        json!({ "job_id": job2_id }),
    )
    .await;
    assert_eq!(retried2["state"], "queued");
    assert_eq!(server.service.process_capture_queue().await.unwrap(), 1);

    let done2 = mcp_call(&http, base, 8, "capture_job", json!({ "job_id": job2_id })).await;
    assert_eq!(done2["state"], "done");
    assert_eq!(done2["parts_done"], 1);
    assert_eq!(done2["parts_total"], 1);
    assert_eq!(done2["retryable"], false);
}

#[tokio::test]
async fn confirm_new_entity_omits_default_person_and_resolves_any_entry_type() {
    let bare_mention_llm = json!({
        "summary": "Note about Ephen",
        "operations": [{
            "op": "create_note",
            "entry_type": "decision",
            "title": "Ephen partnership",
            "body": "Discussed robotics work with [[Ephen]].",
            "entity_mentions": ["Ephen"],
            "quotes": ["Discussed robotics work with Ephen."]
        }]
    })
    .to_string();

    let typed_mention_llm = json!({
        "summary": "Visit Armenia",
        "operations": [{
            "op": "create_note",
            "entry_type": "event",
            "title": "Trip to Yerevan",
            "body": "Flying to [[Armenia]].",
            "entity_mentions": [{
                "mention": "Armenia",
                "expected_type": "person",
                "context_hints": []
            }],
            "quotes": ["Flying to Armenia."]
        }]
    })
    .to_string();

    let chat = Arc::new(ScriptedChatModel::new(
        "scripted/confirm-new-entity",
        [bare_mention_llm, typed_mention_llm],
    ));
    let server = start_server_with_chat(chat.clone()).await;
    let http = Client::new();
    let base = &server.base_url;

    // 1. Bare unknown entity mention -> ConfirmNewEntity { proposed_type: None }, NOT "person".
    let cs1: Value = http
        .post(format!("{base}/v1/capture"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "source_kind": "cli",
            "source_reference": "bare-1",
            "content": "Discussed robotics work with Ephen."
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cs1["status"], "needs_clarification");
    assert_eq!(cs1["clarifications"].as_array().unwrap().len(), 1);
    let q1 = &cs1["clarifications"][0];
    assert_eq!(q1["kind"]["kind"], "confirm_new_entity");
    assert_eq!(q1["kind"]["mention"], "Ephen");
    assert!(q1["kind"].get("proposed_type").is_none());
    assert_eq!(
        q1["prompt"],
        "No existing entity named `Ephen` found; pick a type to create it, or skip?"
    );

    // Check the request's json_schema sent to the LLM enforces {mention, expected_type} and enum from catalog.
    let recorded_reqs = chat.requests();
    let schema = recorded_reqs[0].json_schema.as_ref().unwrap();
    let variants = schema["properties"]["operations"]["items"]["oneOf"]
        .as_array()
        .unwrap();
    let create_entity = variants
        .iter()
        .find(|v| v["properties"]["op"]["enum"][0] == "create_entity")
        .unwrap();
    let create_entity_types = create_entity["properties"]["entry_type"]["enum"]
        .as_array()
        .unwrap();
    assert!(create_entity_types.contains(&json!("organization")));
    assert!(!create_entity_types.contains(&json!("decision")));
    let create_note = variants
        .iter()
        .find(|v| v["properties"]["op"]["enum"][0] == "create_note")
        .unwrap();
    let mention_schema = &create_note["properties"]["entity_mentions"]["items"];
    assert_eq!(
        mention_schema["required"],
        json!(["mention", "expected_type"])
    );
    let expected_type_enum = mention_schema["properties"]["expected_type"]["enum"]
        .as_array()
        .unwrap();
    assert!(expected_type_enum.contains(&json!("organization")));
    assert!(expected_type_enum.contains(&json!("concept")));

    let cs1_id = cs1["id"].as_str().unwrap();
    let q1_id = q1["question_id"].as_str().unwrap();

    // Resolving with entry_type: "organization" creates an organization entity.
    let resolved1: Value = http
        .post(format!("{base}/v1/changesets/{cs1_id}/resolve"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "answers": [{
                "question_id": q1_id,
                "answer": {
                    "kind": "create_new_entity",
                    "entry_type": "organization",
                    "title": "Ephen"
                }
            }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resolved1["status"], "pending_review");

    let committed1: Value = http
        .post(format!("{base}/v1/changesets/{cs1_id}/commit"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(committed1["status"], "applied");
    let created_ephen = &committed1["undo_log"]["records"][0]["after"];
    assert_eq!(created_ephen["entry_type"], "organization");
    assert_eq!(created_ephen["title"], "Ephen");

    // 2. Proposed type ("person") can still be overridden by the user to "place".
    let cs2: Value = http
        .post(format!("{base}/v1/capture"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "source_kind": "cli",
            "source_reference": "override-1",
            "content": "Flying to Armenia."
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cs2["status"], "needs_clarification");
    let q2 = &cs2["clarifications"][0];
    assert_eq!(q2["kind"]["proposed_type"], "person");
    assert_eq!(
        q2["prompt"],
        "No existing `person` named `Armenia` found; create a new entity, pick another type, or skip?"
    );

    let cs2_id = cs2["id"].as_str().unwrap();
    let q2_id = q2["question_id"].as_str().unwrap();
    let resolved2: Value = http
        .post(format!("{base}/v1/changesets/{cs2_id}/resolve"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "answers": [{
                "question_id": q2_id,
                "answer": {
                    "kind": "create_new_entity",
                    "entry_type": "place",
                    "title": "Armenia"
                }
            }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resolved2["status"], "pending_review");
    let committed2: Value = http
        .post(format!("{base}/v1/changesets/{cs2_id}/commit"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(committed2["status"], "applied");
    let created_armenia = &committed2["undo_log"]["records"][0]["after"];
    assert_eq!(created_armenia["entry_type"], "place");
    assert_eq!(created_armenia["title"], "Armenia");
}
