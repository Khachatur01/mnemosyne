//! mnemosyne-web in front of a real mnemosyne-server: the app is served with a
//! strict content security policy, API calls pass through with the caller's
//! token, and nothing outside `/api/v1/` reaches the server.

use std::sync::Arc;
use std::time::Duration;

use mnemosyne_server::{MnemosyneService, ServerConfig, build_router as build_server_router};
use mnemosyne_web::{WebConfig, build_router};
use reqwest::{Client, StatusCode, header};
use serde_json::{Value, json};
use tokio::net::TcpListener;

const OWNER_TOKEN: &str = "mem_owner_web_secret_00001";

async fn serve(router: axum::Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{address}")
}

async fn start_server(root: &std::path::Path) -> String {
    let config = ServerConfig {
        listen_addr: "127.0.0.1:0".parse().unwrap(),
        memory_db_path: root.join("state/memory.turso"),
        raw_archive_path: None,
        owner_token: Some(OWNER_TOKEN.to_owned()),
        owner_names: Vec::new(),
        llm: Default::default(),
        ingest: Default::default(),
        notify: Default::default(),
    };
    let service = Arc::new(MnemosyneService::from_config(&config).await.unwrap());
    serve(build_server_router(service)).await
}

fn web_config(upstream: String) -> WebConfig {
    WebConfig {
        upstream,
        request_timeout: Duration::from_secs(10),
        max_body_bytes: 64 * 1024,
    }
}

#[tokio::test]
async fn serves_the_app_and_passes_api_calls_through() {
    let directory = tempfile::tempdir().unwrap();
    let server_url = start_server(directory.path()).await;
    let web_url = serve(build_router(web_config(server_url)).unwrap()).await;
    let client = Client::new();

    let index = client.get(format!("{web_url}/")).send().await.unwrap();
    assert_eq!(index.status(), StatusCode::OK);
    let headers = index.headers().clone();
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    let policy = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(policy.contains("script-src 'self'"));
    assert!(policy.contains("frame-ancestors 'none'"));
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert!(index.text().await.unwrap().contains("app.js"));

    for (path, content_type) in [
        ("/app.js", "text/javascript"),
        ("/admin.js", "text/javascript"),
        ("/graph.js", "text/javascript"),
        ("/v2.js", "text/javascript"),
        ("/style.css", "text/css"),
        ("/icon.svg", "image/svg+xml"),
    ] {
        let asset = client.get(format!("{web_url}{path}")).send().await.unwrap();
        assert_eq!(asset.status(), StatusCode::OK, "{path}");
        assert!(
            asset.headers()[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with(content_type)
        );
        if path.ends_with(".js") {
            let js_body = asset.text().await.unwrap();
            assert!(
                !js_body.contains(".innerHTML") && !js_body.contains("outerHTML"),
                "{path} must never assign to innerHTML/outerHTML"
            );
        }
    }
    let missing = client
        .get(format!("{web_url}/secrets.txt"))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    // The token travels with the call; the server decides.
    let session: Value = client
        .get(format!("{web_url}/api/v1/session"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(session["reminders_available"].is_boolean());
    assert!(session["entry_types"].is_array());
    assert!(session.get("spaces").is_none());

    let anonymous = client
        .get(format!("{web_url}/api/v1/session"))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(anonymous.headers()[header::CACHE_CONTROL], "no-store");
    let error: Value = anonymous.json().await.unwrap();
    assert!(error["code"].is_string());

    // Writes, query strings, and entry reads pass through unchanged.
    let created = client
        .post(format!("{web_url}/api/v1/entries"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "entry_type": "decision",
            "title": "Renew passport",
            "body": "Before the March trip.",
            "fields": { "destination": "Paris" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    let created: Value = created.json().await.unwrap();
    let entry_id = created["entry_id"].as_str().unwrap().to_owned();

    let entry: Value = client
        .get(format!("{web_url}/api/v1/entries/{entry_id}"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(entry["status"], "active");
    assert_eq!(entry["fields"]["destination"], "Paris");

    let health = client
        .get(format!("{web_url}/api/healthz"))
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);

    // v2 endpoints pass through cleanly: tables, query, dossier, changesets, briefing, export.
    let person: Value = client
        .post(format!("{web_url}/api/v1/entries"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({ "entry_type": "person", "title": "Aram Petrosyan" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let person_id = person["entry_id"].as_str().unwrap();

    let table_resp = client
        .post(format!("{web_url}/api/v1/tables"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "slug": "expenses",
            "title": "Expenses",
            "columns": [
                { "name": "payee", "column_type": { "kind": "entity_ref", "target_types": ["person"] }, "required": true },
                { "name": "amount", "column_type": { "kind": "money", "default_currency": "USD" }, "required": true }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(table_resp.status(), StatusCode::CREATED);

    let row_resp = client
        .post(format!("{web_url}/api/v1/tables/expenses/rows"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({ "cells": { "payee": person_id, "amount": 42.5 } }))
        .send()
        .await
        .unwrap();
    assert_eq!(row_resp.status(), StatusCode::CREATED);

    let query_resp: Value = client
        .post(format!("{web_url}/api/v1/tables/query"))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({ "from": "expenses", "limit": 50 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(query_resp["rows"].as_array().unwrap().len(), 1);

    let dossier: Value = client
        .get(format!("{web_url}/api/v1/entities/{person_id}/dossier"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dossier["table_slices"].as_array().unwrap().len(), 1);

    for (method, path) in [
        (reqwest::Method::GET, "/api/v1/tables"),
        (reqwest::Method::GET, "/api/v1/changesets"),
        (reqwest::Method::GET, "/api/v1/briefing?scope=today"),
        (reqwest::Method::POST, "/api/v1/export/obsidian"),
        (reqwest::Method::POST, "/api/v1/export/json"),
    ] {
        let resp = client
            .request(method, format!("{web_url}{path}"))
            .bearer_auth(OWNER_TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{path}");
    }
}

#[tokio::test]
async fn refuses_other_paths_methods_and_large_bodies() {
    let directory = tempfile::tempdir().unwrap();
    let server_url = start_server(directory.path()).await;
    let web_url = serve(build_router(web_config(server_url)).unwrap()).await;
    let client = Client::new();

    for path in ["/api/mcp", "/api/v2/session", "/api/"] {
        let response = client
            .post(format!("{web_url}{path}"))
            .bearer_auth(OWNER_TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }

    let other_method = client
        .request(
            reqwest::Method::OPTIONS,
            format!("{web_url}/api/v1/session"),
        )
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(other_method.status(), StatusCode::METHOD_NOT_ALLOWED);

    let too_large = client
        .post(format!("{web_url}/api/v1/entries"))
        .bearer_auth(OWNER_TOKEN)
        .header(header::CONTENT_TYPE, "application/json")
        .body(vec![b' '; 128 * 1024])
        .send()
        .await
        .unwrap();
    assert_eq!(too_large.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn reports_an_unreachable_server_and_rejects_bad_upstreams() {
    let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_url = format!("http://{}", unused.local_addr().unwrap());
    drop(unused);
    let web_url = serve(build_router(web_config(dead_url)).unwrap()).await;

    let response = Client::new()
        .get(format!("{web_url}/api/v1/session"))
        .bearer_auth(OWNER_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let error: Value = response.json().await.unwrap();
    assert_eq!(error["code"], "upstream_unavailable");

    assert!(build_router(web_config("ftp://example.org".to_owned())).is_err());
    assert!(build_router(web_config("localhost:8080".to_owned())).is_err());
}
