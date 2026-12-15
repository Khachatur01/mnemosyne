//! Linking a chat account: a user asks for a one-time code, a bot redeems it
//! for a token of the user's, and can sign that token out again.

use std::collections::BTreeSet;
use std::sync::Arc;

use mnemosyne_core::SpaceId;
use mnemosyne_llm::ModelRouter;
use mnemosyne_notify::NotifyConfig;
use mnemosyne_policy::{Operation, PrincipalKind, SpaceRole};
use mnemosyne_server::{
    MembershipConfig, MnemosyneService, PrincipalConfig, ServerConfig, SpaceConfig, TokenConfig,
    build_router,
};
use mnemosyne_store::{Committer, SpaceRepository};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::net::TcpListener;

const ALICE_TOKEN: &str = "mem_alice_link_secret_0000001";
const AGENT_TOKEN: &str = "mem_agent_link_secret_0000002";

struct TestServer {
    base_url: String,
    client: Client,
    _directory: tempfile::TempDir,
}

impl TestServer {
    async fn start(with_notify_database: bool) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let private = SpaceId::new("private").unwrap();
        let space_path = root.join("spaces/private");
        SpaceRepository::init_or_open(&space_path, Committer::default()).unwrap();

        let token = |id: &str, principal: &str, raw: &str, operations| TokenConfig {
            id: id.to_owned(),
            principal: principal.to_owned(),
            description: None,
            token_hash: None,
            token_file: None,
            raw_token: Some(raw.to_owned()),
            spaces: BTreeSet::from([private.clone()]),
            operations,
        };
        let config = ServerConfig {
            listen_addr: "127.0.0.1:0".parse().unwrap(),
            index_db_path: root.join("state/index.turso"),
            policy_db_path: root.join("state/policy.turso"),
            raw_archive_path: None,
            committer_name: "memory-test".to_owned(),
            committer_email: "memory-test@localhost".to_owned(),
            spaces: vec![SpaceConfig {
                id: private.clone(),
                path: space_path,
                sensitive: false,
                owner_names: Vec::new(),
            }],
            principals: vec![
                PrincipalConfig {
                    id: "alice".to_owned(),
                    display_name: "Alice".to_owned(),
                    kind: PrincipalKind::User,
                },
                PrincipalConfig {
                    id: "assistant".to_owned(),
                    display_name: "Assistant".to_owned(),
                    kind: PrincipalKind::Agent,
                },
            ],
            memberships: vec![
                MembershipConfig {
                    space: private.clone(),
                    principal: "alice".to_owned(),
                    role: SpaceRole::owner(),
                },
                MembershipConfig {
                    space: private.clone(),
                    principal: "assistant".to_owned(),
                    role: SpaceRole::agent_only(),
                },
            ],
            tokens: vec![
                token("tok-alice", "alice", ALICE_TOKEN, Operation::all()),
                token(
                    "tok-agent",
                    "assistant",
                    AGENT_TOKEN,
                    Operation::agent_default(),
                ),
            ],
            llm: Default::default(),
            ingest: Default::default(),
            notify: NotifyConfig {
                db_path: with_notify_database.then(|| root.join("state/notify.turso")),
                ..NotifyConfig::default()
            },
        };
        let service = Arc::new(
            MnemosyneService::from_config_with_models(&config, ModelRouter::default())
                .await
                .unwrap(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = build_router(service);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            base_url: format!("http://{address}"),
            client: Client::new(),
            _directory: directory,
        }
    }

    async fn ask_for_code(&self, token: &str) -> (StatusCode, Value) {
        self.call(
            self.client
                .post(format!("{}/v1/notifications/link-codes", self.base_url))
                .bearer_auth(token),
        )
        .await
    }

    async fn redeem(&self, code: &str) -> (StatusCode, Value) {
        self.call(
            self.client
                .post(format!("{}/v1/link-codes/redeem", self.base_url))
                .json(&json!({ "code": code, "label": "telegram 42" })),
        )
        .await
    }

    async fn call(&self, request: reqwest::RequestBuilder) -> (StatusCode, Value) {
        let response = request.send().await.unwrap();
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    async fn session(&self, token: &str) -> (StatusCode, Value) {
        self.call(
            self.client
                .get(format!("{}/v1/session", self.base_url))
                .bearer_auth(token),
        )
        .await
    }
}

#[tokio::test]
async fn a_code_yields_a_narrower_token_once_and_the_link_can_be_signed_out() {
    let server = TestServer::start(true).await;

    let (status, view) = server.ask_for_code(ALICE_TOKEN).await;
    assert_eq!(status, StatusCode::CREATED);
    let code = view["code"].as_str().unwrap().to_owned();
    assert_eq!(code.len(), 14, "XXXX-XXXX-XXXX");

    // Typed loosely, as a person would.
    let typed = code.replace('-', " ").to_lowercase();
    let (status, linked) = server.redeem(&typed).await;
    assert_eq!(status, StatusCode::OK, "{linked}");
    assert_eq!(linked["principal"]["principal_id"], "alice");
    let operations: Vec<&str> = linked["operations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|operation| operation.as_str().unwrap())
        .collect();
    assert!(operations.contains(&"manage_notifications"));
    assert!(operations.contains(&"review_inbox"));
    assert!(!operations.contains(&"administer"), "{operations:?}");
    assert!(!operations.contains(&"manage_space"), "{operations:?}");

    let chat_token = linked["token"].as_str().unwrap();
    let (status, session) = server.session(chat_token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(session["principal"]["principal_id"], "alice");
    assert_eq!(session["admin"], false);

    let (status, _) = server.redeem(&code).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "a code works once");

    // Only link tokens sign out this way.
    let (status, _) = server
        .call(
            server
                .client
                .delete(format!("{}/v1/notifications/link", server.base_url))
                .bearer_auth(ALICE_TOKEN),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = server.session(ALICE_TOKEN).await;
    assert_eq!(status, StatusCode::OK);

    let (status, unlinked) = server
        .call(
            server
                .client
                .delete(format!("{}/v1/notifications/link", server.base_url))
                .bearer_auth(chat_token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{unlinked}");
    let (status, _) = server.session(chat_token).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "the link token is revoked"
    );
}

#[tokio::test]
async fn agents_and_strangers_cannot_ask_for_codes_and_bad_codes_are_refused() {
    let server = TestServer::start(true).await;

    let (status, _) = server.ask_for_code(AGENT_TOKEN).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "agents are not users");
    let (status, _) = server.ask_for_code("mem_nobody_nobody_nobody_0").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = server
        .call(
            server
                .client
                .post(format!("{}/v1/link-codes/redeem", server.base_url))
                .json(&json!({ "code": "too-short" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, _) = server.redeem("0000-0000-0000").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn guessing_codes_pauses_redemption() {
    let server = TestServer::start(true).await;
    let (_, view) = server.ask_for_code(ALICE_TOKEN).await;
    let code = view["code"].as_str().unwrap().to_owned();

    for _ in 0..10 {
        let (status, _) = server.redeem("0000-0000-0000").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
    let (status, body) = server.redeem(&code).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(body["code"], "too_many_attempts");
}

#[tokio::test]
async fn linking_needs_the_notify_database() {
    let server = TestServer::start(false).await;
    let (status, body) = server.ask_for_code(ALICE_TOKEN).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
}
