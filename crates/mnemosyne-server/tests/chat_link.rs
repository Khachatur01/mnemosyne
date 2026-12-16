//! Linking a chat account: the owner asks for a one-time code, and a bot
//! redeems it for the owner token.

use std::sync::Arc;

use mnemosyne_llm::ModelRouter;
use mnemosyne_notify::NotifyConfig;
use mnemosyne_server::{MnemosyneService, ServerConfig, build_router};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::net::TcpListener;

const OWNER_TOKEN: &str = "mnem_owner_link_secret_0000001";

struct TestServer {
    base_url: String,
    client: Client,
    _directory: tempfile::TempDir,
}

impl TestServer {
    async fn start(with_notify_database: bool) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let mut config = ServerConfig::in_state_dir(&root.join("state"));
        config.owner_token = Some(OWNER_TOKEN.to_owned());
        config.notify = NotifyConfig {
            db_path: with_notify_database.then(|| root.join("state/notify.turso")),
            ..NotifyConfig::default()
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
async fn a_code_yields_the_owner_token_once() {
    let server = TestServer::start(true).await;

    let (status, view) = server.ask_for_code(OWNER_TOKEN).await;
    assert_eq!(status, StatusCode::CREATED);
    let code = view["code"].as_str().unwrap().to_owned();
    assert_eq!(code.len(), 14, "XXXX-XXXX-XXXX");

    // Typed loosely, as a person would.
    let typed = code.replace('-', " ").to_lowercase();
    let (status, linked) = server.redeem(&typed).await;
    assert_eq!(status, StatusCode::OK, "{linked}");
    assert_eq!(linked["token"], OWNER_TOKEN);
    let (status, _) = server.session(OWNER_TOKEN).await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = server.redeem(&code).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "a code works once");
}

#[tokio::test]
async fn strangers_cannot_ask_for_codes_and_bad_codes_are_refused() {
    let server = TestServer::start(true).await;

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
    let (_, view) = server.ask_for_code(OWNER_TOKEN).await;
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
    let (status, body) = server.ask_for_code(OWNER_TOKEN).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
}
