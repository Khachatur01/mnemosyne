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
        capture: Default::default(),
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
    assert!(policy.contains("img-src 'self' blob:"));
    assert!(policy.contains("frame-ancestors 'none'"));
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert!(index.text().await.unwrap().contains("app.js"));

    for (path, content_type) in [
        ("/app.js", "text/javascript"),
        ("/core.js", "text/javascript"),
        ("/views/today.js", "text/javascript"),
        ("/views/ask.js", "text/javascript"),
        ("/views/knowledge.js", "text/javascript"),
        ("/views/graph.js", "text/javascript"),
        ("/views/tables.js", "text/javascript"),
        ("/views/jobs.js", "text/javascript"),
        ("/views/export.js", "text/javascript"),
        ("/views/settings.js", "text/javascript"),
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
            for forbidden in [
                "innerHTML",
                "outerHTML",
                "insertAdjacentHTML",
                "document.write",
                "style:",
            ] {
                assert!(
                    !js_body.contains(forbidden),
                    "{path} must never use {forbidden}"
                );
            }
        }
    }
    for removed in ["/admin.js", "/v2.js", "/graph.js"] {
        let gone = client
            .get(format!("{web_url}{removed}"))
            .send()
            .await
            .unwrap();
        assert_eq!(gone.status(), StatusCode::NOT_FOUND, "{removed}");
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
    assert!(session["triggers_available"].is_boolean());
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

fn collect_core_exports(core_js: &str) -> Vec<String> {
    let prefixes = [
        "export async function ",
        "export function ",
        "export const ",
        "export let ",
        "export class ",
    ];
    let mut exports = Vec::new();
    for line in core_js.lines() {
        let trimmed = line.trim_start();
        if let Some(after_kw) = prefixes
            .iter()
            .find_map(|prefix| trimmed.strip_prefix(prefix))
        {
            let name: String = after_kw
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_' || *ch == '$')
                .collect();
            if !name.is_empty() {
                exports.push(name);
            }
        }
    }
    exports
}

fn parse_core_imports(js_src: &str) -> (std::collections::HashSet<String>, usize) {
    let mut imported = std::collections::HashSet::new();
    for spec in ["\"./core.js\";", "\"../core.js\";"] {
        if let Some(from_pos) = js_src.find(spec) {
            let prefix = &js_src[..from_pos];
            if let Some(import_pos) = prefix.rfind("import") {
                let block = &prefix[import_pos..];
                if let (Some(open), Some(close)) = (block.find('{'), block.rfind('}')) {
                    for item in block[open + 1..close].split(',') {
                        let name = item.split(" as ").next().unwrap_or("").trim();
                        if !name.is_empty() {
                            imported.insert(name.to_owned());
                        }
                    }
                    return (imported, from_pos + spec.len());
                }
            }
        }
    }
    (imported, 0)
}

fn scan_non_string_identifiers(
    src: &str,
) -> (
    std::collections::HashSet<String>,
    std::collections::HashSet<String>,
) {
    use std::collections::HashSet;

    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut idents = HashSet::new();
    let mut locals = HashSet::new();
    let mut template_brace_depths: Vec<usize> = Vec::new();
    let mut brace_depth: usize = 0;
    let mut prev_non_ws = b'\0';
    let mut prev_word = String::new();
    let mut idx = 0;

    let is_ident_start = |b: u8| b.is_ascii_alphabetic() || b == b'_' || b == b'$';
    let is_ident_cont = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';

    let skip_template_chunk =
        |bytes: &[u8], mut pos: usize, depths: &mut Vec<usize>, brace_depth: &mut usize| -> usize {
            while pos < bytes.len() {
                if bytes[pos] == b'\\' {
                    pos += 2;
                    continue;
                }
                if bytes[pos] == b'`' {
                    pos += 1;
                    break;
                }
                if bytes[pos] == b'$' && pos + 1 < bytes.len() && bytes[pos + 1] == b'{' {
                    depths.push(*brace_depth);
                    *brace_depth += 1;
                    pos += 2;
                    break;
                }
                pos += 1;
            }
            pos
        };

    while idx < len {
        let b = bytes[idx];
        let next = bytes.get(idx + 1).copied().unwrap_or(b'\0');
        if b.is_ascii_whitespace() {
            idx += 1;
            continue;
        }
        if b == b'/' && next == b'/' {
            idx += 2;
            while idx < len && bytes[idx] != b'\n' {
                idx += 1;
            }
            continue;
        }
        if b == b'/' && next == b'*' {
            idx += 2;
            while idx + 1 < len && !(bytes[idx] == b'*' && bytes[idx + 1] == b'/') {
                idx += 1;
            }
            idx = (idx + 2).min(len);
            continue;
        }
        if b == b'"' || b == b'\'' {
            let quote = b;
            idx += 1;
            while idx < len && bytes[idx] != quote {
                idx += if bytes[idx] == b'\\' { 2 } else { 1 };
            }
            idx = (idx + 1).min(len);
            prev_non_ws = quote;
            prev_word.clear();
            continue;
        }
        if b == b'`' {
            idx = skip_template_chunk(bytes, idx + 1, &mut template_brace_depths, &mut brace_depth);
            prev_non_ws = b'`';
            prev_word.clear();
            continue;
        }
        if b == b'{' {
            brace_depth += 1;
            idx += 1;
            prev_non_ws = b'{';
            prev_word.clear();
            continue;
        }
        if b == b'}' {
            brace_depth = brace_depth.saturating_sub(1);
            if template_brace_depths.last().copied() == Some(brace_depth) {
                template_brace_depths.pop();
                idx = skip_template_chunk(
                    bytes,
                    idx + 1,
                    &mut template_brace_depths,
                    &mut brace_depth,
                );
                prev_non_ws = b'`';
                prev_word.clear();
                continue;
            }
            idx += 1;
            prev_non_ws = b'}';
            prev_word.clear();
            continue;
        }
        if is_ident_start(b) {
            let mut end = idx + 1;
            while end < len && is_ident_cont(bytes[end]) {
                end += 1;
            }
            let word = &src[idx..end];
            let mut lookahead = end;
            while lookahead < len && bytes[lookahead].is_ascii_whitespace() {
                lookahead += 1;
            }
            let after = bytes.get(lookahead).copied().unwrap_or(b'\0');
            if prev_non_ws != b'.' && after != b':' {
                if matches!(
                    prev_word.as_str(),
                    "function" | "const" | "let" | "var" | "class"
                ) {
                    locals.insert(word.to_owned());
                } else {
                    idents.insert(word.to_owned());
                }
            }
            prev_word = word.to_owned();
            prev_non_ws = bytes[end - 1];
            idx = end;
            continue;
        }
        prev_non_ws = b;
        prev_word.clear();
        idx += 1;
    }

    (idents, locals)
}

#[test]
fn js_assets_avoid_inline_styles_raw_replace_children_and_missing_core_imports() {
    let assets_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let core_js = std::fs::read_to_string(assets_dir.join("core.js")).unwrap();
    let core_exports = collect_core_exports(&core_js);
    assert!(!core_exports.is_empty(), "expected exports in core.js");
    assert!(
        !core_js.contains("style:"),
        "core.js must not use inline style: attributes (blocked by CSP style-src 'self')"
    );

    let js_files = [
        "app.js",
        "views/today.js",
        "views/ask.js",
        "views/knowledge.js",
        "views/graph.js",
        "views/tables.js",
        "views/jobs.js",
        "views/export.js",
        "views/settings.js",
    ];

    for rel in js_files {
        let content = std::fs::read_to_string(assets_dir.join(rel)).unwrap();
        assert!(
            !content.contains("style:"),
            "{rel} must not use inline style: attributes (blocked by CSP style-src 'self')"
        );
        assert!(
            !content.contains(".replaceChildren("),
            "{rel} must use core.js setChildren() instead of raw .replaceChildren()"
        );

        let (imported, body_start) = parse_core_imports(&content);
        let (idents, locals) = scan_non_string_identifiers(&content[body_start..]);
        let missing: Vec<&str> = core_exports
            .iter()
            .filter(|sym| {
                idents.contains(sym.as_str())
                    && !locals.contains(sym.as_str())
                    && !imported.contains(sym.as_str())
            })
            .map(String::as_str)
            .collect();
        assert!(
            missing.is_empty(),
            "{rel} references core.js export(s) without importing them: {missing:?}"
        );
    }
}
