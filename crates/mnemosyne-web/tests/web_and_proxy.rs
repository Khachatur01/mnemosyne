//! mnemosyne-web in front of a real mnemosyne-server: the app is served with a
//! strict content security policy, API calls pass through with the caller's
//! token, and nothing outside `/api/v1/` reaches the server.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use mnemosyne_core::SpaceId;
use mnemosyne_policy::{Operation, PrincipalKind, SpaceRole};
use mnemosyne_server::{
    MembershipConfig, MnemosyneService, PrincipalConfig, ServerConfig, SpaceConfig, TokenConfig,
    build_router as build_server_router,
};
use mnemosyne_web::{WebConfig, build_router};
use reqwest::{Client, StatusCode, header};
use serde_json::{Value, json};
use tokio::net::TcpListener;

const ALICE_TOKEN: &str = "mem_alice_web_secret_00001";

async fn serve(router: axum::Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{address}")
}

async fn start_server(root: &std::path::Path) -> String {
    let private = SpaceId::new("private").unwrap();
    let config = ServerConfig {
        listen_addr: "127.0.0.1:0".parse().unwrap(),
        index_db_path: root.join("state/index.turso"),
        policy_db_path: root.join("state/policy.turso"),
        raw_archive_path: None,
        committer_name: "memory-test".to_owned(),
        committer_email: "memory-test@localhost".to_owned(),
        spaces: vec![SpaceConfig {
            id: private.clone(),
            path: root.join("spaces/private"),
            sensitive: false,
            owner_names: Vec::new(),
        }],
        principals: vec![PrincipalConfig {
            id: "alice".to_owned(),
            display_name: "Alice".to_owned(),
            kind: PrincipalKind::User,
        }],
        memberships: vec![MembershipConfig {
            space: private.clone(),
            principal: "alice".to_owned(),
            role: SpaceRole::owner(),
        }],
        tokens: vec![TokenConfig {
            id: "tok-alice".to_owned(),
            principal: "alice".to_owned(),
            description: None,
            token_hash: None,
            token_file: None,
            raw_token: Some(ALICE_TOKEN.to_owned()),
            spaces: BTreeSet::from([private]),
            operations: Operation::all(),
        }],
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
        .bearer_auth(ALICE_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(session["principal"]["principal_id"], "alice");
    assert_eq!(session["spaces"][0]["space_id"], "private");

    let anonymous = client
        .get(format!("{web_url}/api/v1/session"))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(anonymous.headers()[header::CACHE_CONTROL], "no-store");
    let error: Value = anonymous.json().await.unwrap();
    assert!(error["code"].is_string());

    // Writes, query strings and nested entry paths pass through unchanged.
    let proposal = client
        .post(format!("{web_url}/api/v1/spaces/private/inbox"))
        .bearer_auth(ALICE_TOKEN)
        .json(&json!({
            "entry_type": "commitment",
            "title": "Renew passport",
            "body": "Before the March trip.",
            "due": "2027-02-01"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(proposal.status(), StatusCode::CREATED);
    let proposal: Value = proposal.json().await.unwrap();
    let inbox_path = proposal["inbox_path"].as_str().unwrap().to_owned();

    let commitments: Value = client
        .get(format!(
            "{web_url}/api/v1/commitments?spaces=private&include_inbox=true"
        ))
        .bearer_auth(ALICE_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(commitments["commitments"][0]["title"], "Renew passport");

    let entry: Value = client
        .get(format!(
            "{web_url}/api/v1/spaces/private/entries/{inbox_path}"
        ))
        .bearer_auth(ALICE_TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(entry["status"], "inbox");

    let health = client
        .get(format!("{web_url}/api/healthz"))
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);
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
            .bearer_auth(ALICE_TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }

    let delete = client
        .delete(format!("{web_url}/api/v1/session"))
        .bearer_auth(ALICE_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(delete.status(), StatusCode::METHOD_NOT_ALLOWED);

    let too_large = client
        .post(format!("{web_url}/api/v1/spaces/private/inbox"))
        .bearer_auth(ALICE_TOKEN)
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
        .bearer_auth(ALICE_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let error: Value = response.json().await.unwrap();
    assert_eq!(error["code"], "upstream_unavailable");

    assert!(build_router(web_config("ftp://example.org".to_owned())).is_err());
    assert!(build_router(web_config("localhost:8080".to_owned())).is_err());
}
