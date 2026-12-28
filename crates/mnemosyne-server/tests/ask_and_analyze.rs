use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use mnemosyne_llm::{ChatModel, LlmTask, ModelRouter, ScriptedChatModel};
use mnemosyne_server::{MnemosyneService, ServerConfig, ServiceOptions, build_router};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::net::TcpListener;

const OWNER_TOKEN: &str = "mnem_owner_secret_for_m5_tests";

struct RunningServer {
    base_url: String,
    _temp_dir: tempfile::TempDir,
}

async fn start_with_router(router: ModelRouter) -> RunningServer {
    let temp_dir = tempfile::tempdir().unwrap();
    let state = temp_dir.path().join("state");
    let mut config = ServerConfig::in_state_dir(&state);
    config.raw_archive_path = Some(state.join("raw"));
    config.owner_token = Some(OWNER_TOKEN.to_owned());

    let service = Arc::new(
        MnemosyneService::from_config_with_models(&config, router)
            .await
            .unwrap(),
    );

    let app = build_router(service);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    RunningServer {
        base_url: format!("http://{addr}"),
        _temp_dir: temp_dir,
    }
}

async fn start_dynamic_admin_server() -> RunningServer {
    let temp_dir = tempfile::tempdir().unwrap();
    let state = temp_dir.path().join("state");
    let mut config = ServerConfig::in_state_dir(&state);
    config.raw_archive_path = Some(state.join("raw"));
    config.owner_token = Some(OWNER_TOKEN.to_owned());

    let service = Arc::new(
        MnemosyneService::from_config_with_options(&config, ServiceOptions::default())
            .await
            .unwrap(),
    );
    let app = build_router(service);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    RunningServer {
        base_url: format!("http://{addr}"),
        _temp_dir: temp_dir,
    }
}

async fn rest(
    http: &Client,
    base: &str,
    method: reqwest::Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = http
        .request(method, format!("{base}{path}"))
        .bearer_auth(OWNER_TOKEN);
    if let Some(payload) = body {
        req = req.json(&payload);
    }
    let resp = req.send().await.unwrap();
    let status = resp.status();
    let val = resp.json().await.unwrap_or(Value::Null);
    (status, val)
}

async fn mcp_call(http: &Client, base: &str, tool: &str, arguments: Value) -> Value {
    http.post(format!("{base}/mcp"))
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
        .unwrap()
}

fn mcp_payload(reply: &Value) -> Value {
    let text = reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("expected MCP result, got {reply}"));
    serde_json::from_str(text).unwrap()
}

async fn seed_world(http: &Client, base: &str) -> (String, String, String, String, String) {
    let (status, aram) = rest(
        http,
        base,
        reqwest::Method::POST,
        "/v1/entries",
        Some(json!({
            "entry_type": "person",
            "title": "Aram Petrosyan",
            "fields": { "role": "VP Engineering" },
            "body": "Leads core infrastructure at ATG."
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{aram}");
    let aram_id = aram["entry_id"].as_str().unwrap().to_owned();

    // Update tracked field to create field history.
    let (status, _) = rest(
        http,
        base,
        reqwest::Method::PATCH,
        &format!("/v1/entries/{aram_id}"),
        Some(json!({
            "fields": { "role": "CTO" },
            "valid_from": "2026-06-01"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Backlinked note referencing Aram.
    let (status, note) = rest(
        http,
        base,
        reqwest::Method::POST,
        "/v1/entries",
        Some(json!({
            "entry_type": "decision",
            "title": "Q4 Architecture Review",
            "body": format!("Agreed with [[{aram_id}|Aram Petrosyan]] on Turso single-file store.")
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{note}");
    let note_id = note["entry_id"].as_str().unwrap().to_owned();

    // Sensitive table: salary-history.
    let (status, _) = rest(
        http,
        base,
        reqwest::Method::POST,
        "/v1/tables",
        Some(json!({
            "slug": "salary-history",
            "title": "Salary History",
            "sensitive": true,
            "columns": [
                { "name": "person_id", "column_type": { "kind": "entity_ref", "target_types": ["person"] }, "required": true },
                { "name": "amount", "column_type": { "kind": "money", "default_currency": "USD" }, "required": true },
                { "name": "valid_from", "column_type": { "kind": "date" }, "required": true }
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, sal_row) = rest(
        http,
        base,
        reqwest::Method::POST,
        "/v1/tables/salary-history/rows",
        Some(json!({
            "cells": { "person_id": aram_id, "amount": 185000, "valid_from": "2026-06-01" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{sal_row}");
    let sal_row_id = sal_row["row_id"].as_str().unwrap().to_owned();

    // Non-sensitive tables: renovation-budget & renovation-payments.
    let (status, _) = rest(
        http,
        base,
        reqwest::Method::POST,
        "/v1/tables",
        Some(json!({
            "slug": "renovation-budget",
            "title": "Renovation Budget",
            "columns": [
                { "name": "category", "column_type": { "kind": "text" }, "required": true },
                { "name": "budgeted", "column_type": { "kind": "money", "default_currency": "USD" }, "required": true }
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, _) = rest(
        http,
        base,
        reqwest::Method::POST,
        "/v1/tables",
        Some(json!({
            "slug": "renovation-payments",
            "title": "Renovation Payments",
            "review_policy": "auto_apply",
            "columns": [
                { "name": "budget_id", "column_type": { "kind": "row_ref", "target_table": "renovation-budget" }, "required": true },
                { "name": "amount", "column_type": { "kind": "money", "default_currency": "USD" }, "required": true },
                { "name": "paid_on", "column_type": { "kind": "date" }, "required": false }
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, elec_budget) = rest(
        http,
        base,
        reqwest::Method::POST,
        "/v1/tables/renovation-budget/rows",
        Some(json!({ "cells": { "category": "Electrical", "budgeted": 5000 } })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let elec_budget_id = elec_budget["row_id"].as_str().unwrap().to_owned();

    let (status, pay1) = rest(
        http,
        base,
        reqwest::Method::POST,
        "/v1/tables/renovation-payments/rows",
        Some(json!({
            "cells": { "budget_id": elec_budget_id, "amount": 1200, "paid_on": "2026-12-10" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let pay1_id = pay1["row_id"].as_str().unwrap().to_owned();

    let (status, pay2) = rest(
        http,
        base,
        reqwest::Method::POST,
        "/v1/tables/renovation-payments/rows",
        Some(json!({
            "cells": { "budget_id": elec_budget_id, "amount": 350.5, "paid_on": "2026-12-15" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let pay2_id = pay2["row_id"].as_str().unwrap().to_owned();

    (aram_id, note_id, sal_row_id, pay1_id, pay2_id)
}

#[tokio::test]
async fn m5_sensitive_table_blocks_untrusted_without_allow_sensitive_and_allows_raw_fallback() {
    let untrusted = Arc::new(ScriptedChatModel::new("untrusted-anthropic", []));
    let router = ModelRouter::default()
        .with_chat_model(
            LlmTask::Plan,
            untrusted.clone() as Arc<dyn ChatModel>,
            false,
        )
        .with_chat_model(LlmTask::Ask, untrusted.clone() as Arc<dyn ChatModel>, false)
        .with_chat_model(
            LlmTask::Analyze,
            untrusted.clone() as Arc<dyn ChatModel>,
            false,
        );
    let server = start_with_router(router).await;
    let http = Client::new();
    let base = &server.base_url;

    let (aram_id, _note_id, sal_row_id, _pay1, _pay2) = seed_world(&http, base).await;

    let salary_plan = json!({
        "table_queries": [{
            "from": "salary-history",
            "select": []
        }],
        "entity_dossiers": [],
        "briefings": [],
        "searches": []
    })
    .to_string();

    // 1a. Without allow_raw_fallback -> 403 Forbidden over REST.
    untrusted.push_answer(salary_plan.clone());
    let (status, err) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/ask",
        Some(json!({ "question": "What is Aram's salary?" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{err}");
    assert_eq!(err["code"], "sensitive_model_required");

    // 1b. Over MCP without allow_raw_fallback -> JSON-RPC error -32003.
    untrusted.push_answer(salary_plan.clone());
    let mcp_err = mcp_call(
        &http,
        base,
        "ask_world",
        json!({ "question": "What is Aram's salary?" }),
    )
    .await;
    assert_eq!(mcp_err["error"]["code"], -32003, "{mcp_err}");

    // 1c. With allow_raw_fallback: true -> returns raw SQL rows with answer: null!
    untrusted.push_answer(salary_plan);
    let (status, raw_resp) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/ask",
        Some(json!({
            "question": "What is Aram's salary?",
            "allow_raw_fallback": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{raw_resp}");
    assert_eq!(raw_resp["answer"], Value::Null);
    assert_eq!(raw_resp["sensitive_data_touched"], true);
    assert_eq!(
        raw_resp["synthesis_skipped_reason"],
        "sensitive_model_required"
    );
    assert_eq!(
        raw_resp["raw_results"]["table_results"][0]["result"]["rows"][0]["amount"]["amount"],
        185000.0
    );
    assert!(
        raw_resp["citations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["kind"] == "row" && c["id"] == sal_row_id)
    );

    // 1d. Also test sensitive OKF entry (`entry_type: "sensitive"`) via analyze_world.
    let (status, sens_entry) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/entries",
        Some(json!({
            "entry_type": "sensitive",
            "title": "Private health note",
            "body": format!("Secret medical detail regarding [[{aram_id}|Aram Petrosyan]].")
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{sens_entry}");

    let (status, dossier_err) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/analyze",
        Some(json!({
            "preset": "entity_dossier_brief",
            "entity_id": aram_id
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{dossier_err}");

    // CRITICAL PRIVACY ASSERTION: untrusted ScriptedChatModel NEVER received any sensitive row data or secret entry body!
    for req in untrusted.requests() {
        assert!(
            !req.user.contains("185000")
                && !req.user.contains(&sal_row_id)
                && !req.user.contains("Secret medical detail"),
            "untrusted model received sensitive data: {}",
            req.user
        );
    }
}

#[tokio::test]
async fn m8_ordered_routes_no_cross_fallback_and_owner_controlled_allow_sensitive() {
    let untrusted_fast = Arc::new(ScriptedChatModel::new("untrusted-fast", []));
    let trusted_claude = Arc::new(ScriptedChatModel::new("trusted-claude", []));
    // `analyze` is intentionally left unconfigured to prove zero implicit cross-route fallback!
    let router = ModelRouter::default()
        .with_chat_model(
            LlmTask::Plan,
            untrusted_fast.clone() as Arc<dyn ChatModel>,
            false,
        )
        .with_chat_route(
            LlmTask::Ask,
            [
                (untrusted_fast.clone() as Arc<dyn ChatModel>, false),
                (trusted_claude.clone() as Arc<dyn ChatModel>, true),
            ],
        );
    let server = start_with_router(router).await;
    let http = Client::new();
    let base = &server.base_url;

    let (aram_id, _note_id, sal_row_id, _pay1, _pay2) = seed_world(&http, base).await;

    // Empty `analyze` fails with 503 NotConfigured even when `ask` and `plan` are configured.
    let (status, unconfigured_err) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/analyze",
        Some(json!({
            "preset": "entity_dossier_brief",
            "entity_id": aram_id
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{unconfigured_err}"
    );
    assert_eq!(unconfigured_err["code"], "not_configured");

    // Non-sensitive `ask` -> uses `untrusted_fast` (first in `ask`).
    untrusted_fast.push_answer(
        json!({
            "table_queries": [{ "from": "renovation-budget", "select": [] }],
            "entity_dossiers": [],
            "briefings": [],
            "searches": []
        })
        .to_string(),
    );
    untrusted_fast.push_answer(
        json!({
            "answer": "Budget retrieved using untrusted_fast.",
            "cited_ids": []
        })
        .to_string(),
    );
    let (status, normal_resp) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/ask",
        Some(json!({ "question": "What is the renovation budget?" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{normal_resp}");
    assert_eq!(normal_resp["sensitive_data_touched"], false);
    assert_eq!(trusted_claude.requests().len(), 0);

    // Sensitive `ask` -> skips `untrusted_fast` and routes to `trusted_claude`!
    untrusted_fast.push_answer(
        json!({
            "table_queries": [{ "from": "salary-history", "select": [] }],
            "entity_dossiers": [],
            "briefings": [],
            "searches": []
        })
        .to_string(),
    );
    trusted_claude.push_answer(
        json!({
            "answer": format!("Aram's salary is $185,000 USD [row:{sal_row_id}]."),
            "cited_ids": [format!("row:{sal_row_id}")]
        })
        .to_string(),
    );

    let (status, resp) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/ask",
        Some(json!({ "question": "What is Aram's salary?" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{resp}");
    assert_eq!(resp["sensitive_data_touched"], true);
    assert_eq!(resp["synthesis_skipped_reason"], Value::Null);
    assert!(resp["answer"].as_str().unwrap().contains("185,000"));
    assert_eq!(resp["citations"].as_array().unwrap().len(), 1);
    assert_eq!(resp["citations"][0]["id"], sal_row_id);

    // `trusted_claude` received the sensitive synthesis request; `untrusted_fast` never saw 185000!
    assert_eq!(trusted_claude.requests().len(), 1);
    assert!(trusted_claude.requests()[0].user.contains("185000"));
    for req in untrusted_fast.requests() {
        assert!(!req.user.contains("185000"));
    }

    // Dynamic admin test: `anthropic` adapter with `allow_sensitive: true` works for sensitive `analyze`!
    let seen_anthropic_calls: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    async fn fake_anthropic_messages(
        State(seen): State<Arc<Mutex<Vec<Value>>>>,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        seen.lock().unwrap().push(body);
        Json(json!({
            "model": "claude-sonnet-4",
            "stop_reason": "end_turn",
            "content": [{
                "type": "text",
                "text": "{\"answer\": \"Confidential brief via owner-trusted Anthropic.\", \"cited_ids\": []}"
            }]
        }))
    }
    let fake_app = Router::new()
        .route("/v1/messages", post(fake_anthropic_messages))
        .with_state(seen_anthropic_calls.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fake_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, fake_app).await.unwrap();
    });

    let dyn_server = start_dynamic_admin_server().await;
    let dyn_base = &dyn_server.base_url;
    let (status, _) = rest(
        &http,
        dyn_base,
        reqwest::Method::POST,
        "/v1/admin/actions",
        Some(json!({
            "action": "put_model_provider",
            "name": "trusted_anthropic",
            "adapter": "anthropic",
            "base_url": format!("http://{fake_addr}"),
            "allow_sensitive": true,
            "api_key": { "set": "sk-test" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, route_ok) = rest(
        &http,
        dyn_base,
        reqwest::Method::POST,
        "/v1/admin/actions",
        Some(json!({
            "action": "route_task",
            "task": "analyze",
            "targets": [{ "provider": "trusted_anthropic", "model": "claude-sonnet-4" }]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{route_ok}");

    let (status, sens_note) = rest(
        &http,
        dyn_base,
        reqwest::Method::POST,
        "/v1/entries",
        Some(json!({
            "entry_type": "person",
            "title": "Bob",
            "sensitive": true,
            "body": "Confidential record."
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let bob_id = sens_note["entry_id"].as_str().unwrap();

    let (status, brief_res) = rest(
        &http,
        dyn_base,
        reqwest::Method::POST,
        "/v1/analyze",
        Some(json!({
            "preset": "entity_dossier_brief",
            "entity_id": bob_id
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{brief_res}");
    assert_eq!(
        brief_res["answer"],
        "Confidential brief via owner-trusted Anthropic."
    );
    assert_eq!(seen_anthropic_calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn m5_ask_world_sql_sum_and_analyze_world_presets_over_http_and_mcp() {
    let cloud = Arc::new(ScriptedChatModel::new("cloud-chat", []));
    let router = ModelRouter::default()
        .with_chat_model(LlmTask::Plan, cloud.clone() as Arc<dyn ChatModel>, false)
        .with_chat_model(LlmTask::Ask, cloud.clone() as Arc<dyn ChatModel>, false)
        .with_chat_model(LlmTask::Analyze, cloud.clone() as Arc<dyn ChatModel>, false);
    let server = start_with_router(router).await;
    let http = Client::new();
    let base = &server.base_url;

    // Seed non-sensitive entities, notes, triggers, and tables (NO sensitive tables/entries for this test).
    let (status, aram) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/entries",
        Some(json!({
            "entry_type": "person",
            "title": "Aram Petrosyan",
            "fields": { "role": "CTO" },
            "body": "Leads infrastructure."
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let aram_id = aram["entry_id"].as_str().unwrap().to_owned();

    let (status, reflection) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/entries",
        Some(json!({
            "entry_type": "concept",
            "title": "Weekly Reflection",
            "fields": { "date": "2026-12-20" },
            "body": format!("High energy week working with [[{aram_id}|Aram Petrosyan]] on renovation planning.")
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let reflection_id = reflection["entry_id"].as_str().unwrap().to_owned();

    // Context trigger (pull-only) for Aram 1:1 prep + completed/dismissed triggers for SelfPatterns.
    let (status, _) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/triggers",
        Some(json!({
            "title": "Ask Aram about Q1 hiring",
            "condition": { "kind": "context", "context_kind": "person", "entity_id": aram_id },
            "context_entity_id": aram_id
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, t_done) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/triggers",
        Some(json!({
            "title": "Review blueprint",
            "condition": { "kind": "once", "at": "2026-12-22T10:00:00Z" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let t_done_id = t_done["trigger_id"].as_str().unwrap();
    let (status, _) = rest(
        &http,
        base,
        reqwest::Method::POST,
        &format!("/v1/triggers/{t_done_id}/done"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, t_dismiss) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/triggers",
        Some(json!({
            "title": "Optional meetup",
            "condition": { "kind": "once", "at": "2026-12-23T10:00:00Z" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let t_dismiss_id = t_dismiss["trigger_id"].as_str().unwrap();
    let (status, _) = rest(
        &http,
        base,
        reqwest::Method::POST,
        &format!("/v1/triggers/{t_dismiss_id}/dismiss"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Tables: renovation-budget, renovation-payments, energy-log.
    for schema in [
        json!({
            "slug": "renovation-budget",
            "title": "Renovation Budget",
            "columns": [
                { "name": "category", "column_type": { "kind": "text" }, "required": true },
                { "name": "budgeted", "column_type": { "kind": "money", "default_currency": "USD" }, "required": true }
            ]
        }),
        json!({
            "slug": "renovation-payments",
            "title": "Renovation Payments",
            "review_policy": "auto_apply",
            "columns": [
                { "name": "budget_id", "column_type": { "kind": "row_ref", "target_table": "renovation-budget" }, "required": true },
                { "name": "amount", "column_type": { "kind": "money", "default_currency": "USD" }, "required": true },
                { "name": "paid_on", "column_type": { "kind": "date" }, "required": false }
            ]
        }),
        json!({
            "slug": "energy-log",
            "title": "Energy Log",
            "columns": [
                { "name": "date", "column_type": { "kind": "date" }, "required": true },
                { "name": "score", "column_type": { "kind": "integer" }, "required": true },
                { "name": "notes", "column_type": { "kind": "text" }, "required": false }
            ]
        }),
    ] {
        let (status, _) = rest(
            &http,
            base,
            reqwest::Method::POST,
            "/v1/tables",
            Some(schema),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    let (status, elec_budget) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/tables/renovation-budget/rows",
        Some(json!({ "cells": { "category": "Electrical", "budgeted": 5000 } })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let elec_budget_id = elec_budget["row_id"].as_str().unwrap().to_owned();

    let (status, pay1) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/tables/renovation-payments/rows",
        Some(json!({ "cells": { "budget_id": elec_budget_id, "amount": 1200, "paid_on": "2026-12-10" } })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let pay1_id = pay1["row_id"].as_str().unwrap().to_owned();

    let (status, pay2) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/tables/renovation-payments/rows",
        Some(json!({ "cells": { "budget_id": elec_budget_id, "amount": 350.5, "paid_on": "2026-12-15" } })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let pay2_id = pay2["row_id"].as_str().unwrap().to_owned();

    let (status, energy_row) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/tables/energy-log/rows",
        Some(json!({ "cells": { "date": "2026-12-21", "score": 9, "notes": "Deep focus" } })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let energy_row_id = energy_row["row_id"].as_str().unwrap().to_owned();

    // Acceptance Test 3: ask_world("total renovation payments") via SQL SUM + [row:...] citations (HTTP + MCP).
    let sum_plan = json!({
        "table_queries": [{
            "from": "renovation-payments",
            "select": [{
                "agg": "sum",
                "column": { "column": "amount" },
                "alias": "total_payments"
            }]
        }],
        "entity_dossiers": [],
        "briefings": [],
        "searches": []
    })
    .to_string();
    let sum_synthesis = json!({
        "answer": format!("Total renovation payments are $1,550.50 [row:{pay1_id}] [row:{pay2_id}]."),
        "cited_ids": [format!("row:{pay1_id}"), format!("row:{pay2_id}")]
    })
    .to_string();

    cloud.push_answer(sum_plan.clone());
    cloud.push_answer(sum_synthesis.clone());
    let (status, ask_http) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/ask",
        Some(json!({ "question": "total renovation payments" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ask_http}");
    assert_eq!(ask_http["sensitive_data_touched"], false);
    assert_eq!(
        ask_http["raw_results"]["table_results"][0]["result"]["rows"][0]["total_payments"],
        1550.5
    );
    assert!(ask_http["answer"].as_str().unwrap().contains("1,550.50"));
    assert_eq!(ask_http["citations"].as_array().unwrap().len(), 2);

    cloud.push_answer(sum_plan);
    cloud.push_answer(sum_synthesis);
    let ask_mcp = mcp_payload(
        &mcp_call(
            &http,
            base,
            "ask_world",
            json!({ "question": "total renovation payments" }),
        )
        .await,
    );
    assert_eq!(
        ask_mcp["raw_results"]["table_results"][0]["result"]["rows"][0]["total_payments"],
        1550.5
    );
    assert_eq!(ask_mcp["citations"].as_array().unwrap().len(), 2);

    // Acceptance Test 4a: EntityDossierBrief (HTTP + MCP).
    let dossier_synth = json!({
        "answer": format!("1:1 prep for Aram Petrosyan [entry:{aram_id}]: open context item to ask about Q1 hiring, recent note [entry:{reflection_id}]."),
        "cited_ids": [format!("entry:{aram_id}"), format!("entry:{reflection_id}")]
    })
    .to_string();
    cloud.push_answer(dossier_synth.clone());
    let (status, dossier_http) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/analyze",
        Some(json!({
            "preset": "entity_dossier_brief",
            "entity_id": aram_id
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{dossier_http}");
    assert_eq!(dossier_http["retrieval_summary"]["dossiers_loaded"], 1);
    assert_eq!(dossier_http["retrieval_summary"]["briefings_loaded"], 1);
    assert!(
        !dossier_http["raw_results"]["briefings"][0]["context_triggers"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(dossier_http["citations"].as_array().unwrap().len(), 2);

    cloud.push_answer(dossier_synth);
    let dossier_mcp = mcp_payload(
        &mcp_call(
            &http,
            base,
            "analyze_world",
            json!({
                "preset": "entity_dossier_brief",
                "entity_id": aram_id
            }),
        )
        .await,
    );
    assert_eq!(dossier_mcp["retrieval_summary"]["dossiers_loaded"], 1);

    // Acceptance Test 4b: BudgetVsActual (HTTP + MCP).
    let bva_synth = json!({
        "answer": format!("Electrical budgeted $5,000 [row:{elec_budget_id}] vs actual $1,550.50 [row:{pay1_id}] [row:{pay2_id}] (remaining $3,449.50)."),
        "cited_ids": [format!("row:{elec_budget_id}"), format!("row:{pay1_id}"), format!("row:{pay2_id}")]
    })
    .to_string();
    cloud.push_answer(bva_synth.clone());
    let (status, bva_http) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/analyze",
        Some(json!({
            "preset": "budget_vs_actual",
            "payments_table": "renovation-payments",
            "budget_table": "renovation-budget",
            "group_by_column": "category",
            "amount_column": "amount",
            "budget_column": "budgeted",
            "from_date": "2026-12-01",
            "to_date": "2026-12-31"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{bva_http}");
    let comp = &bva_http["raw_results"]["extra"]["budget_vs_actual"][0];
    assert_eq!(comp["group"], "Electrical");
    assert_eq!(comp["budgeted"], 5000.0);
    assert_eq!(comp["actual"], 1550.5);
    assert_eq!(comp["variance"], 3449.5);
    assert_eq!(comp["over_budget"], false);
    assert_eq!(bva_http["citations"].as_array().unwrap().len(), 3);

    cloud.push_answer(bva_synth);
    let bva_mcp = mcp_payload(
        &mcp_call(
            &http,
            base,
            "analyze_world",
            json!({
                "preset": "budget_vs_actual",
                "payments_table": "renovation-payments",
                "budget_table": "renovation-budget",
                "group_by_column": "category",
                "amount_column": "amount",
                "budget_column": "budgeted"
            }),
        )
        .await,
    );
    assert_eq!(
        bva_mcp["raw_results"]["extra"]["budget_vs_actual"][0]["actual"],
        1550.5
    );

    // Acceptance Test 4c: SelfPatterns (HTTP + MCP).
    let patterns_synth = json!({
        "answer": format!("High energy focus [row:{energy_row_id}] with reflection [entry:{reflection_id}]; 1 done and 1 dismissed trigger."),
        "cited_ids": [format!("row:{energy_row_id}"), format!("entry:{reflection_id}")]
    })
    .to_string();
    cloud.push_answer(patterns_synth.clone());
    let (status, pat_http) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/analyze",
        Some(json!({
            "preset": "self_patterns",
            "from_date": "2026-12-01",
            "to_date": "2030-12-31",
            "include_tables": ["energy-log"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{pat_http}");
    assert_eq!(pat_http["raw_results"]["extra"]["trigger_stats"]["done"], 1);
    assert_eq!(
        pat_http["raw_results"]["extra"]["trigger_stats"]["dismissed"],
        1
    );
    assert_eq!(pat_http["retrieval_summary"]["table_queries_run"], 1);
    assert_eq!(pat_http["citations"].as_array().unwrap().len(), 2);

    cloud.push_answer(patterns_synth);
    let pat_mcp = mcp_payload(
        &mcp_call(
            &http,
            base,
            "analyze_world",
            json!({
                "preset": "self_patterns",
                "from_date": "2026-12-01",
                "to_date": "2030-12-31",
                "include_tables": ["energy-log"]
            }),
        )
        .await,
    );
    assert_eq!(pat_mcp["raw_results"]["extra"]["trigger_stats"]["done"], 1);

    // Reject unknown fields and inverted date range.
    let (status, _) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/ask",
        Some(json!({ "question": "hi", "surprise": true })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/analyze",
        Some(json!({
            "preset": "self_patterns",
            "from_date": "2026-12-31",
            "to_date": "2026-12-01"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn ask_world_survives_hallucinated_unknown_table_query() {
    let model = Arc::new(ScriptedChatModel::new("fake-local", []));
    let router = ModelRouter::default()
        .with_chat_model(LlmTask::Plan, model.clone() as Arc<dyn ChatModel>, true)
        .with_chat_model(LlmTask::Ask, model.clone() as Arc<dyn ChatModel>, true);
    let server = start_with_router(router).await;
    let http = Client::new();
    let base = &server.base_url;

    let (status, created) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/entries",
        Some(json!({
            "entry_type": "concept",
            "title": "DRN",
            "body": "DRN is a distributed resource naming protocol."
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let drn_id = created["entry_id"].as_str().unwrap().to_owned();

    model.push_answer(
        json!({
            "table_queries": [{
                "from": "concept",
                "select": []
            }],
            "entity_dossiers": [],
            "briefings": [],
            "searches": []
        })
        .to_string(),
    );
    model.push_answer(
        json!({
            "answer": format!("DRN is a distributed resource naming protocol [entry:{drn_id}]."),
            "cited_ids": [format!("entry:{drn_id}")]
        })
        .to_string(),
    );

    let (status, reply) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/ask",
        Some(json!({ "question": "What is DRN?" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["retrieval_summary"]["table_queries_run"], 0);
    assert!(
        reply["answer"]
            .as_str()
            .unwrap()
            .contains("distributed resource naming protocol")
    );
    assert_eq!(reply["citations"].as_array().unwrap().len(), 1);
}
