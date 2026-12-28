use std::sync::Arc;

use base64::Engine as _;
use mnemosyne_server::{MnemosyneService, ServerConfig, build_router};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::net::TcpListener;

const OWNER_TOKEN: &str = "mnem_owner_secret_for_m2_tests";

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

    let service = Arc::new(MnemosyneService::from_config(&config).await.unwrap());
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

async fn mcp_call(http: &Client, base_url: &str, id: i64, name: &str, arguments: Value) -> Value {
    let reply = http
        .post(format!("{base_url}/mcp"))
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
async fn rest_tables_query_attachments_merge_and_dossier_end_to_end() {
    let server = start_server().await;
    let http = Client::new();
    let base = &server.base_url;

    // 1. Attachments round-trip over REST.
    let receipt_bytes = b"%PDF-1.4\nelectrical-invoice";
    let unauth_attach = http
        .post(format!("{base}/v1/attachments"))
        .body(receipt_bytes.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_attach.status(), StatusCode::UNAUTHORIZED);

    let upload_resp = http
        .post(format!("{base}/v1/attachments?filename=invoice.pdf"))
        .bearer_auth(OWNER_TOKEN)
        .header("content-type", "application/pdf")
        .body(receipt_bytes.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(upload_resp.status(), StatusCode::CREATED);
    let upload_meta: Value = upload_resp.json().await.unwrap();
    let sha256 = upload_meta["sha256"].as_str().unwrap().to_owned();
    let attach_ref = upload_meta["attachment_ref"].as_str().unwrap().to_owned();
    assert_eq!(attach_ref, format!("attachment:{sha256}"));

    let download_resp = http
        .get(format!("{base}/v1/attachments/{sha256}"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(download_resp.status(), StatusCode::OK);
    assert_eq!(
        download_resp.headers().get("content-type").unwrap(),
        "application/pdf"
    );
    assert_eq!(download_resp.bytes().await.unwrap().as_ref(), receipt_bytes);

    // 2. Create entities & backlinked note.
    let aram_dup: Value = http
        .post(format!("{base}/v1/entries"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({ "entry_type": "person", "title": "Aram P." }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let aram_dup_id = aram_dup["entry_id"].as_str().unwrap().to_owned();

    let aram: Value = http
        .post(format!("{base}/v1/entries"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "entry_type": "person",
            "title": "Aram Petrosyan",
            "fields": { "role": "CTO" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let aram_id = aram["entry_id"].as_str().unwrap().to_owned();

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

    let note: Value = http
        .post(format!("{base}/v1/entries"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "entry_type": "decision",
            "title": "Aram annual review",
            "body": format!("Discussed promotion with [[{aram_id}|Aram]].")
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let note_id = note["entry_id"].as_str().unwrap().to_owned();

    // 3. Create tables over REST.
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
                { "name": "receipt", "column_type": { "kind": "attachment" }, "required": false }
            ]
        }),
        json!({
            "slug": "salary-history",
            "title": "Salary History",
            "sensitive": true,
            "columns": [
                { "name": "person_id", "column_type": { "kind": "entity_ref", "target_types": ["person"] }, "required": true },
                { "name": "amount", "column_type": { "kind": "money", "default_currency": "USD" }, "required": true },
                { "name": "valid_from", "column_type": { "kind": "date" }, "required": true },
                { "name": "valid_to", "column_type": { "kind": "date" }, "required": false }
            ]
        }),
        json!({
            "slug": "org-memberships",
            "title": "Org Memberships",
            "columns": [
                { "name": "person_id", "column_type": { "kind": "entity_ref", "target_types": ["person"] }, "required": true },
                { "name": "org_id", "column_type": { "kind": "entity_ref", "target_types": ["organization"] }, "required": true },
                { "name": "role", "column_type": { "kind": "text" }, "required": true }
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

    let listed: Value = http
        .get(format!("{base}/v1/tables"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed["tables"].as_array().unwrap().len(), 4);

    // 4. Insert renovation rows & run join + SUM(amount) query.
    let budget_elec: Value = http
        .post(format!("{base}/v1/tables/renovation-budget/rows"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({ "cells": { "category": "Electrical", "budgeted": 5000 } }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let elec_id = budget_elec["row_id"].as_str().unwrap().to_owned();

    let pay1: Value = http
        .post(format!("{base}/v1/tables/renovation-payments/rows"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "cells": { "budget_id": elec_id, "amount": 1200, "receipt": attach_ref }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pay1_id = pay1["row_id"].as_str().unwrap().to_owned();

    let _pay2: Value = http
        .post(format!("{base}/v1/tables/renovation-payments/rows"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "cells": { "budget_id": elec_id, "amount": 350.5 }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Hard-deleting referenced budget row returns 409 Conflict unless `force=true`.
    let blocked_del = http
        .delete(format!(
            "{base}/v1/tables/renovation-budget/rows/{elec_id}?hard=true"
        ))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_del.status(), StatusCode::CONFLICT);

    let sum_query: Value = http
        .post(format!("{base}/v1/tables/query"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "from": "renovation-payments",
            "joins": [{
                "kind": "inner",
                "table": "renovation-budget",
                "on_left": { "table": "renovation-payments", "column": "budget_id" },
                "on_right": { "table": "renovation-budget", "column": "_row_id" }
            }],
            "group_by": [{ "table": "renovation-budget", "column": "category" }],
            "select": [
                { "agg": "col", "column": { "table": "renovation-budget", "column": "category" } },
                { "agg": "sum", "column": { "table": "renovation-payments", "column": "amount" }, "alias": "total_spent" }
            ]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sum_query["rows"][0]["category"], "Electrical");
    assert_eq!(sum_query["rows"][0]["total_spent"], 1550.5);

    // SQL injection / reserved keyword / limit > 500 returns 400 Bad Request.
    let bad_query = http
        .post(format!("{base}/v1/tables/query"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({ "from": "salary-history", "limit": 501 }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_query.status(), StatusCode::BAD_REQUEST);

    let bad_col = http
        .post(format!("{base}/v1/tables"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "slug": "bad-tbl",
            "title": "Bad",
            "columns": [{ "name": "select", "column_type": { "kind": "text" } }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_col.status(), StatusCode::BAD_REQUEST);

    // 5. Salary history + merge_entities + AsOfDate + Entity Dossier.
    let sal_early: Value = http
        .post(format!("{base}/v1/tables/salary-history/rows"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "cells": {
                "person_id": aram_dup_id,
                "amount": 75000,
                "valid_from": "2025-01-01",
                "valid_to": "2025-09-01"
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sal_early_id = sal_early["row_id"].as_str().unwrap().to_owned();

    let _sal_curr: Value = http
        .post(format!("{base}/v1/tables/salary-history/rows"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "cells": {
                "person_id": aram_id,
                "amount": 95000,
                "valid_from": "2025-09-01"
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let _mem: Value = http
        .post(format!("{base}/v1/tables/org-memberships/rows"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "cells": {
                "person_id": aram_id,
                "org_id": atg_id,
                "role": "CTO"
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let merge_resp: Value = http
        .post(format!("{base}/v1/entities/merge"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({ "source_id": aram_dup_id, "target_id": aram_id }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(merge_resp["table_rows_rewritten"], 1);

    let refreshed_sal: Value = http
        .get(format!(
            "{base}/v1/tables/salary-history/rows/{sal_early_id}"
        ))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(refreshed_sal["cells"]["person_id"], aram_id);

    let as_of_resp: Value = http
        .post(format!("{base}/v1/tables/query"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "from": "salary-history",
            "filters": [
                { "op": "eq", "column": { "column": "person_id" }, "value": aram_id },
                { "op": "as_of_date", "date": "2025-06-01" }
            ]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(as_of_resp["rows"].as_array().unwrap().len(), 1);
    assert_eq!(as_of_resp["rows"][0]["amount"]["amount"], 75000.0);

    let dossier: Value = http
        .get(format!("{base}/v1/entities/{aram_id}/dossier"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dossier["entry"]["entry_id"], aram_id);
    assert_eq!(dossier["backlinked_notes"][0]["entry"]["entry_id"], note_id);
    let slices = dossier["table_slices"].as_array().unwrap();
    assert_eq!(slices.len(), 2);
    assert_eq!(slices[0]["table"]["slug"], "org-memberships");
    assert_eq!(slices[1]["table"]["slug"], "salary-history");
    assert_eq!(slices[1]["rows"].as_array().unwrap().len(), 2);

    // 6. Update row, alter table, soft-archive row & table.
    let patched_row: Value = http
        .patch(format!(
            "{base}/v1/tables/renovation-payments/rows/{pay1_id}"
        ))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({ "cells": { "amount": 1300 } }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(patched_row["cells"]["amount"]["amount"], 1300.0);

    let altered: Value = http
        .patch(format!("{base}/v1/tables/renovation-payments"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "ops": [
                {
                    "op": "add_column",
                    "column": { "name": "vendor", "column_type": { "kind": "text" }, "required": false }
                }
            ]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(altered["columns"].as_array().unwrap().len(), 4);

    let archived_tbl: Value = http
        .delete(format!("{base}/v1/tables/renovation-payments"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(archived_tbl["status"], "archived");
}

#[tokio::test]
async fn mcp_tables_attachments_and_dossier_end_to_end() {
    let server = start_server().await;
    let http = Client::new();
    let base = &server.base_url;

    let person = mcp_call(
        &http,
        base,
        1,
        "create_entry",
        json!({ "entry_type": "person", "title": "Narek Sargsyan" }),
    )
    .await;
    let person_id = person["entry_id"].as_str().unwrap().to_owned();

    let payload = b"warranty-doc";
    let uploaded = mcp_call(
        &http,
        base,
        2,
        "put_attachment",
        json!({
            "content_base64": base64::engine::general_purpose::STANDARD.encode(payload),
            "filename": "warranty.txt",
            "mime": "text/plain"
        }),
    )
    .await;
    let sha = uploaded["sha256"].as_str().unwrap().to_owned();
    let downloaded = mcp_call(&http, base, 3, "get_attachment", json!({ "sha256": sha })).await;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(downloaded["content_base64"].as_str().unwrap())
        .unwrap();
    assert_eq!(decoded, payload);

    mcp_call(
        &http,
        base,
        4,
        "create_table",
        json!({
            "slug": "vacations",
            "title": "Vacations",
            "columns": [
                { "name": "person_id", "column_type": { "kind": "entity_ref", "target_types": ["person"] }, "required": true },
                { "name": "start_date", "column_type": { "kind": "date" }, "required": true },
                { "name": "days", "column_type": { "kind": "integer" }, "required": true }
            ]
        }),
    )
    .await;

    let list = mcp_call(&http, base, 5, "list_tables", json!({})).await;
    assert_eq!(list["tables"][0]["slug"], "vacations");

    let fetched_tbl = mcp_call(&http, base, 6, "get_table", json!({ "slug": "vacations" })).await;
    assert_eq!(fetched_tbl["title"], "Vacations");

    let row = mcp_call(
        &http,
        base,
        7,
        "insert_row",
        json!({
            "slug": "vacations",
            "cells": { "person_id": person_id, "start_date": "2027-03-10", "days": 10 }
        }),
    )
    .await;
    let row_id = row["row_id"].as_str().unwrap().to_owned();

    let got_row = mcp_call(
        &http,
        base,
        8,
        "get_row",
        json!({ "slug": "vacations", "row_id": row_id }),
    )
    .await;
    assert_eq!(got_row["cells"]["days"], 10);

    let updated_row = mcp_call(
        &http,
        base,
        9,
        "update_row",
        json!({
            "slug": "vacations",
            "row_id": row_id,
            "cells": { "start_date": "2027-03-20" }
        }),
    )
    .await;
    assert_eq!(updated_row["cells"]["start_date"], "2027-03-20");

    let queried = mcp_call(
        &http,
        base,
        10,
        "query_tables",
        json!({
            "from": "vacations",
            "filters": [{ "op": "eq", "column": { "column": "person_id" }, "value": person_id }]
        }),
    )
    .await;
    assert_eq!(queried["rows"].as_array().unwrap().len(), 1);

    let dossier = mcp_call(
        &http,
        base,
        11,
        "entity_dossier",
        json!({ "entry_id": person_id }),
    )
    .await;
    assert_eq!(dossier["table_slices"][0]["table"]["slug"], "vacations");

    mcp_call(
        &http,
        base,
        12,
        "alter_table",
        json!({
            "slug": "vacations",
            "ops": [{
                "op": "add_column",
                "column": { "name": "destination", "column_type": { "kind": "text" }, "required": false }
            }]
        }),
    )
    .await;

    let archived_row = mcp_call(
        &http,
        base,
        13,
        "archive_row",
        json!({ "slug": "vacations", "row_id": row_id }),
    )
    .await;
    assert_eq!(archived_row["mode"], "archived");

    let archived_tbl = mcp_call(
        &http,
        base,
        14,
        "archive_table",
        json!({ "slug": "vacations" }),
    )
    .await;
    assert_eq!(archived_tbl["status"], "archived");
}
