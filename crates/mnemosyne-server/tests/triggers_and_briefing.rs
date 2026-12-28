use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use chrono::{Duration, TimeZone, Utc};
use mnemosyne_llm::{ChatModel, ModelRouter, ScriptedChatModel};
use mnemosyne_notify::{
    ChannelConfig, ChannelKind, DeliveryChannel, DeliveryTime, NotificationPreference,
    NotifyConfig, RecordingChannel,
};
use mnemosyne_server::{MnemosyneService, ServerConfig, build_router};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::net::TcpListener;

const OWNER_TOKEN: &str = "mnem_owner_secret_for_m4_tests";

struct RunningServer {
    base_url: String,
    service: Arc<MnemosyneService>,
    journal: Arc<RecordingChannel>,
    webhook_received: Arc<Mutex<Vec<Value>>>,
    _temp_dir: tempfile::TempDir,
}

async fn start_server(chat: Option<Arc<ScriptedChatModel>>) -> RunningServer {
    let temp_dir = tempfile::tempdir().unwrap();
    let state = temp_dir.path().join("state");

    // Local loopback webhook receiver (never touches external network).
    let webhook_received = Arc::new(Mutex::new(Vec::new()));
    async fn capture_webhook(
        State(store): State<Arc<Mutex<Vec<Value>>>>,
        Json(payload): Json<Value>,
    ) -> StatusCode {
        store.lock().unwrap().push(payload);
        StatusCode::OK
    }
    let hook_app = Router::new()
        .route("/hook", post(capture_webhook))
        .with_state(webhook_received.clone());
    let hook_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hook_addr = hook_listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(hook_listener, hook_app).await.unwrap();
    });

    let mut config = ServerConfig::in_state_dir(&state);
    config.raw_archive_path = Some(state.join("raw"));
    config.owner_token = Some(OWNER_TOKEN.to_owned());
    config.notify = NotifyConfig {
        channels: vec![
            ChannelConfig {
                name: "journal".to_owned(),
                kind: ChannelKind::Log,
                url: None,
                bearer_token_env: None,
                bearer_token_file: None,
                bearer_token: None,
                timeout_seconds: 5,
            },
            ChannelConfig {
                name: "webhook".to_owned(),
                kind: ChannelKind::Webhook,
                url: Some(format!("http://{hook_addr}/hook")),
                bearer_token_env: None,
                bearer_token_file: None,
                bearer_token: None,
                timeout_seconds: 5,
            },
        ],
        preference: Some(NotificationPreference {
            channels: ["journal", "webhook"]
                .into_iter()
                .map(|c| mnemosyne_core::ChannelName::new(c).unwrap())
                .collect(),
            deliver_at: DeliveryTime(chrono::NaiveTime::from_hms_opt(9, 0, 0).unwrap()),
            ..NotificationPreference::default()
        }),
        ..NotifyConfig::default()
    };

    let journal = Arc::new(RecordingChannel::new("journal"));
    let channels: BTreeMap<String, Arc<dyn DeliveryChannel>> = BTreeMap::from([(
        "journal".to_owned(),
        journal.clone() as Arc<dyn DeliveryChannel>,
    )]);
    let router_models = match chat {
        Some(c) => ModelRouter::default().with_chat_model(
            mnemosyne_llm::LlmTask::Capture,
            c as Arc<dyn ChatModel>,
            true,
        ),
        None => ModelRouter::default(),
    };
    let service = Arc::new(
        MnemosyneService::from_config_with_channels(&config, router_models, channels)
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
        journal,
        webhook_received,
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
    let resp: Value = http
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
    resp
}

fn mcp_payload(reply: &Value) -> Value {
    let text = reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("expected MCP result, got {reply}"));
    serde_json::from_str(text).unwrap()
}

#[tokio::test]
async fn m4_http_and_mcp_triggers_briefing_and_reactive_updates_end_to_end() {
    let server = start_server(None).await;
    let http = Client::new();
    let base = &server.base_url;

    // 1. Seed Aram + vacations + renovation-payments + stale entry.
    let (status, aram) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/entries",
        Some(json!({ "entry_type": "person", "title": "Aram", "body": "Friend and architect." })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{aram}");
    let aram_id = aram["entry_id"].as_str().unwrap().to_owned();

    let (status, stale_note) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/entries",
        Some(json!({
            "entry_type": "decision",
            "title": "Old insurance quote",
            "stale_after": "2020-01-01",
            "body": format!("Review with [[{aram_id}|Aram]].")
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{stale_note}");

    let (status, _) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/tables",
        Some(json!({
            "slug": "vacations",
            "title": "Vacations",
            "review_policy": "auto_apply",
            "columns": [
                { "name": "person_id", "column_type": { "kind": "entity_ref", "target_types": ["person"] }, "required": true },
                { "name": "start_date", "column_type": { "kind": "date" }, "required": true }
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, _) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/tables",
        Some(json!({
            "slug": "renovation-payments",
            "title": "Renovation Payments",
            "review_policy": "auto_apply",
            "columns": [
                { "name": "vendor", "column_type": { "kind": "text" }, "required": true },
                { "name": "amount", "column_type": { "kind": "money", "default_currency": "USD" }, "required": true }
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, vac_row) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/tables/vacations/rows",
        Some(json!({ "cells": { "person_id": aram_id, "start_date": "2027-03-10" } })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{vac_row}");
    let vac_row_id = vac_row["row_id"].as_str().unwrap().to_owned();

    // 2. Acceptance Test 1 via HTTP: DataDateRelative shifts when row updates.
    let (status, date_trg) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/triggers",
        Some(json!({
            "title": "Confirm Aram trip logistics",
            "condition": {
                "kind": "data_date_relative",
                "table": "vacations",
                "row_id": vac_row_id,
                "date_column": "start_date",
                "offset_days": -2,
                "deliver_at_local": "09:00:00"
            },
            "linked_entities": [aram_id]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{date_trg}");
    assert_eq!(date_trg["next_eval_at"], "2027-03-08T09:00:00Z");
    let date_trg_id = date_trg["trigger_id"].as_str().unwrap().to_owned();

    let (status, _) = rest(
        &http,
        base,
        reqwest::Method::PATCH,
        &format!("/v1/tables/vacations/rows/{vac_row_id}"),
        Some(json!({ "cells": { "start_date": "2027-03-20" } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, fetched) = rest(
        &http,
        base,
        reqwest::Method::GET,
        &format!("/v1/triggers/{date_trg_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["next_eval_at"], "2027-03-18T09:00:00Z");

    // 3. Acceptance Test 2 via MCP: DataThreshold over renovation-payments.
    let thresh_trg = mcp_payload(
        &mcp_call(
            &http,
            base,
            "create_trigger",
            json!({
                "title": "Renovation over $500k",
                "condition": {
                    "kind": "data_threshold",
                    "query": {
                        "from": "renovation-payments",
                        "select": [{ "agg": "sum", "column": { "column": "amount" } }]
                    },
                    "operator": "gt",
                    "threshold": 500000.0,
                    "cooldown_hours": 24
                }
            }),
        )
        .await,
    );
    let thresh_id = thresh_trg["trigger_id"].as_str().unwrap().to_owned();

    // Insert 400k -> silent on tick.
    rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/tables/renovation-payments/rows",
        Some(json!({ "cells": { "vendor": "V1", "amount": 400000 } })),
    )
    .await;
    let t_base = Utc.with_ymd_and_hms(2027, 2, 1, 10, 0, 0).unwrap();
    let r_under = server.service.run_trigger_tick(t_base).await.unwrap();
    assert_eq!(r_under.fired_events, 0);

    // Insert 150k -> 550k -> fires once + delivers to both journal and loopback webhook!
    rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/tables/renovation-payments/rows",
        Some(json!({ "cells": { "vendor": "V2", "amount": 150000 } })),
    )
    .await;
    let r_over = server
        .service
        .run_trigger_tick(t_base + Duration::minutes(10))
        .await
        .unwrap();
    assert_eq!(r_over.fired_events, 1);
    assert_eq!(r_over.delivered, 2);
    assert_eq!(server.journal.attention_delivered().len(), 1);
    assert_eq!(server.webhook_received.lock().unwrap().len(), 1);

    // Check delivery_attempts recorded via GET /v1/triggers/{id}.
    let (_, thresh_detail) = rest(
        &http,
        base,
        reqwest::Method::GET,
        &format!("/v1/triggers/{thresh_id}"),
        None,
    )
    .await;
    assert_eq!(thresh_detail["events"].as_array().unwrap().len(), 1);
    assert_eq!(
        thresh_detail["events"][0]["attempts"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Inside cooldown: silent!
    let r_cool = server
        .service
        .run_trigger_tick(t_base + Duration::hours(5))
        .await
        .unwrap();
    assert_eq!(r_cool.fired_events, 0);

    // After cooldown: fires again, then snooze for 90 days so it stays quiet during later ticks.
    let r_after_cool = server
        .service
        .run_trigger_tick(t_base + Duration::hours(25))
        .await
        .unwrap();
    assert_eq!(r_after_cool.fired_events, 1);

    let snoozed = mcp_payload(
        &mcp_call(
            &http,
            base,
            "snooze_trigger",
            json!({ "trigger_id": thresh_id, "in": "90d" }),
        )
        .await,
    );
    assert_eq!(snoozed["state"], "snoozed");

    // 4. Acceptance Test 4: Context(Person, aram_id) refuses non-pull_only, never pushes, appears in briefing!
    for bad_mode in ["push", "digest"] {
        let (status, err_body) = rest(
            &http,
            base,
            reqwest::Method::POST,
            "/v1/triggers",
            Some(json!({
                "title": "Ask Aram about roof tiles",
                "condition": {
                    "kind": "context",
                    "context_kind": "person",
                    "entity_id": aram_id
                },
                "delivery_mode": bad_mode
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_mode} -> {err_body}");
    }

    let (status, ctx_trg) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/triggers",
        Some(json!({
            "title": "Ask Aram about roof tiles",
            "body": "Check terracotta samples",
            "condition": {
                "kind": "context",
                "context_kind": "person",
                "entity_id": aram_id
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{ctx_trg}");
    assert_eq!(ctx_trg["delivery_mode"], "pull_only");
    let ctx_id = ctx_trg["trigger_id"].as_str().unwrap().to_owned();

    // Tick at 2027-03-18 fires ONLY DataDateRelative (NOT Context!).
    let journal_before = server.journal.attention_delivered().len();
    let r_vac = server
        .service
        .run_trigger_tick(Utc.with_ymd_and_hms(2027, 3, 18, 9, 0, 0).unwrap())
        .await
        .unwrap();
    assert_eq!(r_vac.fired_events, 1);
    assert_eq!(
        server.journal.attention_delivered().len(),
        journal_before + 1
    );

    // Briefing with entity_id returns Context trigger, due/fired trigger, and stale note.
    let (status, brief_aram) = rest(
        &http,
        base,
        reqwest::Method::GET,
        &format!("/v1/briefing?entity_id={aram_id}&scope=today"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{brief_aram}");
    assert_eq!(brief_aram["context_triggers"].as_array().unwrap().len(), 1);
    assert_eq!(brief_aram["context_triggers"][0]["trigger_id"], ctx_id);
    assert_eq!(brief_aram["due_triggers"].as_array().unwrap().len(), 1);
    assert_eq!(brief_aram["due_triggers"][0]["trigger_id"], date_trg_id);
    assert_eq!(brief_aram["stale_entries"].as_array().unwrap().len(), 1);

    // Briefing with scope=context (no entity_id) via MCP returns all active Context triggers.
    let mcp_brief =
        mcp_payload(&mcp_call(&http, base, "get_briefing", json!({ "scope": "context" })).await);
    assert_eq!(mcp_brief["context_triggers"].as_array().unwrap().len(), 1);
    assert_eq!(mcp_brief["context_triggers"][0]["trigger_id"], ctx_id);

    // 5. Done, Dismiss, List via HTTP & MCP.
    let (status, done) = rest(
        &http,
        base,
        reqwest::Method::POST,
        &format!("/v1/triggers/{date_trg_id}/done"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["state"], "done");

    let dismissed = mcp_payload(
        &mcp_call(
            &http,
            base,
            "dismiss_trigger",
            json!({ "trigger_id": ctx_id }),
        )
        .await,
    );
    assert_eq!(dismissed["state"], "dismissed");

    let (status, listed_done) = rest(
        &http,
        base,
        reqwest::Method::GET,
        "/v1/triggers?state=done",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed_done["triggers"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn digest_triggers_batch_at_deliver_at_and_capture_creates_and_reverts_trigger() {
    let scripted_answer = json!({
        "summary": "Schedule passport reminder",
        "operations": [
            {
                "op": "create_entity",
                "temp_ref": "$new_person_1",
                "entry_type": "person",
                "title": "Narek",
                "quotes": ["Remind me about Narek's passport"]
            },
            {
                "op": "create_trigger",
                "title": "Renew Narek passport",
                "condition": {
                    "kind": "context",
                    "context_kind": "person",
                    "entity_id": "$new_person_1"
                },
                "context_entity": "$new_person_1",
                "quotes": ["Remind me about Narek's passport"]
            }
        ]
    })
    .to_string();

    let server = start_server(Some(Arc::new(ScriptedChatModel::new(
        "m4-scripted",
        vec![scripted_answer],
    ))))
    .await;
    let http = Client::new();
    let base = &server.base_url;

    // Digest triggers scheduled at 07:00 and 07:30 UTC (before deliver_at = 09:00 UTC).
    let day = chrono::NaiveDate::from_ymd_opt(2027, 6, 15).unwrap();
    for (title, hour, min) in [("Digest item A", 7, 0), ("Digest item B", 7, 30)] {
        let at = day.and_hms_opt(hour, min, 0).unwrap().and_utc();
        let (status, created) = rest(
            &http,
            base,
            reqwest::Method::POST,
            "/v1/triggers",
            Some(json!({
                "title": title,
                "condition": { "kind": "once", "at": at },
                "delivery_mode": "digest"
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
    }

    // Tick at 08:00 UTC: both fire into attention_events, ZERO delivered yet!
    let r_early = server
        .service
        .run_trigger_tick(day.and_hms_opt(8, 0, 0).unwrap().and_utc())
        .await
        .unwrap();
    assert_eq!(r_early.fired_events, 2);
    assert_eq!(r_early.delivered, 0);
    assert_eq!(server.journal.attention_delivered().len(), 0);
    assert_eq!(
        r_early.next_wake,
        Some(day.and_hms_opt(9, 0, 0).unwrap().and_utc())
    );

    // Tick at 09:00 UTC: ONE batched digest sent per channel!
    let r_deliver = server
        .service
        .run_trigger_tick(day.and_hms_opt(9, 0, 0).unwrap().and_utc())
        .await
        .unwrap();
    assert_eq!(r_deliver.fired_events, 0);
    assert_eq!(r_deliver.delivered, 2); // 1 batch to journal + 1 batch to webhook
    let journal_msgs = server.journal.attention_delivered();
    assert_eq!(journal_msgs.len(), 1);
    assert_eq!(journal_msgs[0].digest_events.len(), 2);
    let body = journal_msgs[0].body.as_deref().unwrap();
    assert!(body.contains("Digest item A") && body.contains("Digest item B"));

    // Tick again at 09:05: nothing left to deliver.
    let r_after = server
        .service
        .run_trigger_tick(day.and_hms_opt(9, 5, 0).unwrap().and_utc())
        .await
        .unwrap();
    assert_eq!(r_after.delivered, 0);

    // Capture creating entity + Context trigger via $temp_ref, commit, then revert!
    let (status, cs) = rest(
        &http,
        base,
        reqwest::Method::POST,
        "/v1/capture",
        Some(json!({
            "source_kind": "cli",
            "source_reference": "cap-trg-1",
            "content": "Remind me about Narek's passport next time we talk."
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{cs}");
    assert_eq!(cs["status"], "pending_review");
    let chg_id = cs["id"].as_str().unwrap().to_owned();

    let (status, committed) = rest(
        &http,
        base,
        reqwest::Method::POST,
        &format!("/v1/changesets/{chg_id}/commit"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{committed}");
    assert_eq!(committed["status"], "applied");
    let trg_id = committed["undo_log"]["records"][1]["trigger_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let (status, trg_view) = rest(
        &http,
        base,
        reqwest::Method::GET,
        &format!("/v1/triggers/{trg_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{trg_view}");
    assert_eq!(trg_view["delivery_mode"], "pull_only");

    let (status, reverted) = rest(
        &http,
        base,
        reqwest::Method::POST,
        &format!("/v1/changesets/{chg_id}/revert"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reverted}");
    assert_eq!(reverted["status"], "reverted");

    let (status, _) = rest(
        &http,
        base,
        reqwest::Method::GET,
        &format!("/v1/triggers/{trg_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
