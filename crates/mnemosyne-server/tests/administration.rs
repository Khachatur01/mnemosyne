//! The production path: a server opened on an empty state directory makes
//! an admin, and everything else (spaces, people, tokens, models, reminder
//! channels) is configured through the admin API, takes effect at once, and
//! survives a restart.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use mnemosyne_llm::{EmbeddingModel, HashingEmbedder};
use mnemosyne_server::{MnemosyneService, ServiceOptions, build_router};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::net::TcpListener;

struct Running {
    base_url: String,
    service: Arc<MnemosyneService>,
    http: Client,
}

async fn start(state_dir: &Path) -> (Running, Option<std::path::PathBuf>) {
    let (service, admin_token) = MnemosyneService::open(state_dir, ServiceOptions::default())
        .await
        .unwrap();
    let service = Arc::new(service);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = build_router(service.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (
        Running {
            base_url: format!("http://{address}"),
            service,
            http: Client::new(),
        },
        admin_token,
    )
}

impl Running {
    async fn get(&self, token: &str, path: &str) -> (StatusCode, Value) {
        let response = self
            .http
            .get(format!("{}{path}", self.base_url))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    async fn post(&self, token: &str, path: &str, body: Value) -> (StatusCode, Value) {
        let response = self
            .http
            .post(format!("{}{path}", self.base_url))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    async fn act(&self, token: &str, action: Value) -> (StatusCode, Value) {
        self.post(token, "/v1/admin/actions", action).await
    }

    async fn act_ok(&self, token: &str, action: Value) -> Value {
        let (status, body) = self.act(token, action.clone()).await;
        assert_eq!(status, StatusCode::OK, "{action} -> {body}");
        body
    }
}

/// A loopback OpenAI-compatible server: `/v1/models` lists one model and
/// `/v1/embeddings` answers with the hashing test embedder, and
/// `/v1/chat/completions` extracts nothing.
async fn fake_embedding_server() -> String {
    async fn models() -> axum::Json<Value> {
        axum::Json(json!({ "data": [{ "id": "fake-embed" }] }))
    }
    async fn embeddings(axum::Json(request): axum::Json<Value>) -> axum::Json<Value> {
        let inputs: Vec<String> = request["input"]
            .as_array()
            .unwrap()
            .iter()
            .map(|text| text.as_str().unwrap().to_owned())
            .collect();
        let vectors = HashingEmbedder::new(256)
            .embed_batch(&inputs)
            .await
            .unwrap();
        let data: Vec<Value> = vectors
            .iter()
            .enumerate()
            .map(|(index, vector)| json!({ "index": index, "embedding": vector }))
            .collect();
        axum::Json(json!({ "data": data }))
    }
    async fn chat() -> axum::Json<Value> {
        axum::Json(json!({
            "model": "fake-chat",
            "choices": [{ "finish_reason": "stop", "message": { "content": "{\"items\": []}" } }]
        }))
    }
    let router = axum::Router::new()
        .route("/v1/models", axum::routing::get(models))
        .route("/v1/embeddings", axum::routing::post(embeddings))
        .route("/v1/chat/completions", axum::routing::post(chat));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{address}/v1")
}

fn read_token(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap().trim().to_owned()
}

#[tokio::test]
async fn an_empty_state_directory_is_configured_entirely_through_the_api() {
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("state");

    // First start: an admin and its token file, group-readable only.
    let (server, admin_token_path) = start(&state).await;
    let admin_token_path = admin_token_path.expect("first start writes the admin token");
    assert_eq!(admin_token_path, state.join("admin.token"));
    let mode = std::fs::metadata(&admin_token_path)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o640);
    assert_eq!(
        std::fs::metadata(state.join("master.key"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let admin = read_token(&admin_token_path);

    let (status, session) = server.get(&admin, "/v1/session").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(session["admin"], true);
    assert_eq!(session["principal"]["principal_id"], "admin");
    assert_eq!(session["spaces"], json!([]));

    let (_, overview) = server.get(&admin, "/v1/admin").await;
    assert_eq!(overview["revision"]["revision"], 1);
    assert_eq!(overview["settings"]["spaces"], json!([]));
    assert!(
        overview["catalog"]["operations"]
            .as_array()
            .unwrap()
            .contains(&json!("administer"))
    );

    // A space, created on disk and owned by the acting admin.
    let outcome = server
        .act_ok(
            &admin,
            json!({ "action": "put_space", "space_id": "private", "owner_names": ["Alice"] }),
        )
        .await;
    assert_eq!(outcome["revision"], 2);
    assert!(state.join("spaces/private/.git").exists());
    let (_, session) = server.get(&admin, "/v1/session").await;
    assert_eq!(session["spaces"][0]["space_id"], "private");
    assert_eq!(session["spaces"][0]["role"], "owner");

    // A person and a token for them; the secret is shown once.
    server
        .act_ok(&admin, json!({ "action": "put_principal", "principal_id": "alice", "display_name": "Alice", "kind": "user" }))
        .await;
    server
        .act_ok(&admin, json!({ "action": "set_membership", "space_id": "private", "principal_id": "alice", "role": "editor" }))
        .await;
    let issued = server
        .act_ok(
            &admin,
            json!({
                "action": "issue_token",
                "principal_id": "alice",
                "token_id": "alice-laptop",
                "spaces": ["private"],
                "operations": ["search", "read", "list_commitments", "write_inbox", "review_inbox", "manage_notifications"]
            }),
        )
        .await;
    assert_eq!(issued["issued_token"]["token_id"], "alice-laptop");
    let alice = issued["issued_token"]["secret"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, _) = server
        .act(&admin, json!({ "action": "issue_token", "principal_id": "alice", "token_id": "alice-laptop", "spaces": ["private"], "operations": ["read"] }))
        .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "token ids are not silently replaced"
    );

    // Roles are data: a custom role takes effect at once.
    server
        .act_ok(
            &admin,
            json!({ "action": "put_role", "name": "proposer", "description": "Reads and proposes", "operations": ["search", "read", "write_inbox"] }),
        )
        .await;
    server
        .act_ok(
            &admin,
            json!({ "action": "set_membership", "space_id": "private", "principal_id": "alice", "role": "proposer" }),
        )
        .await;
    let (_, session) = server.get(&alice, "/v1/session").await;
    assert_eq!(session["spaces"][0]["role"], "proposer");
    assert_eq!(
        session["spaces"][0]["operations"],
        json!(["search", "read", "write_inbox"])
    );
    let (status, _) = server
        .act(
            &admin,
            json!({ "action": "remove_role", "name": "proposer" }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "a role in use stays");
    let (status, _) = server
        .act(
            &admin,
            json!({ "action": "set_membership", "space_id": "private", "principal_id": "alice", "role": "nonexistent" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, overview) = server.get(&admin, "/v1/admin").await;
    assert!(
        overview["roles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|role| role["name"] == "proposer")
    );
    server
        .act_ok(
            &admin,
            json!({ "action": "set_membership", "space_id": "private", "principal_id": "alice", "role": "editor" }),
        )
        .await;
    server
        .act_ok(
            &admin,
            json!({ "action": "remove_role", "name": "proposer" }),
        )
        .await;

    // Alice works in the new space at once, but cannot administer.
    let (status, proposal) = server
        .post(
            &alice,
            "/v1/spaces/private/inbox",
            json!({ "entry_type": "decision", "title": "Use the train", "body": "Faster than the bus." }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{proposal}");
    let (status, _) = server
        .post(
            &alice,
            "/v1/spaces/private/inbox/review",
            json!({ "inbox_path": proposal["inbox_path"], "decision": "accept" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, denied) = server.get(&alice, "/v1/admin").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(
        denied["error"]
            .as_str()
            .unwrap()
            .contains("operation_not_in_token_scope"),
        "{denied}"
    );
    // A token alice could never use is not issued at all.
    let (status, refused) = server
        .act(
            &admin,
            json!({ "action": "issue_token", "principal_id": "alice", "all_spaces": true, "operations": ["administer"] }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("make them admin first"),
        "{refused}"
    );
    // Malformed actions are refused with a JSON error naming the problem.
    let (status, refused) = server
        .act(
            &admin,
            json!({ "action": "put_channel", "name": "journal", "kind": "log", "url": "https://x.org" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(refused["code"], "bad_request");
    assert!(
        refused["error"].as_str().unwrap().contains("takes no URL"),
        "{refused}"
    );
    let (status, _) = server
        .act(&alice, json!({ "action": "put_principal", "principal_id": "mallory", "display_name": "M", "kind": "user", "admin": true }))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Models: an embedder re-indexes; a provider that cannot be built is refused.
    let embeddings_url = fake_embedding_server().await;
    server
        .act_ok(
            &admin,
            json!({ "action": "put_model_provider", "name": "local", "adapter": "openai-compatible", "base_url": embeddings_url }),
        )
        .await;
    server
        .act_ok(&admin, json!({ "action": "route_task", "task": "embed", "routes": [{ "provider": "local", "model": "fake-embed" }] }))
        .await;
    let (_, search) = server
        .post(&alice, "/v1/search", json!({ "query": "train" }))
        .await;
    assert_eq!(search["hits"][0]["title"], "Use the train");

    server
        .act_ok(
            &admin,
            json!({ "action": "put_model_provider", "name": "anthropic", "adapter": "anthropic" }),
        )
        .await;
    let revision_before = server.get(&admin, "/v1/admin").await.1["revision"]["revision"].clone();
    let (status, refused) = server
        .act(&admin, json!({ "action": "route_task", "task": "chat", "routes": [{ "provider": "anthropic", "model": "claude-opus-5-5" }] }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(
        server.get(&admin, "/v1/admin").await.1["revision"]["revision"],
        revision_before,
        "a refused change writes no revision"
    );
    server
        .act_ok(&admin, json!({ "action": "put_model_provider", "name": "anthropic", "adapter": "anthropic", "api_key": { "set": "sk-ant-test-secret" } }))
        .await;
    server
        .act_ok(&admin, json!({ "action": "route_task", "task": "chat", "routes": [{ "provider": "anthropic", "model": "claude-opus-5-5" }] }))
        .await;
    let (status, _) = server
        .act(
            &admin,
            json!({ "action": "remove_model_provider", "name": "anthropic" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a routed provider stays");

    let (_, overview) = server.get(&admin, "/v1/admin").await;
    assert_eq!(
        overview["stored_secrets"],
        json!(["provider:anthropic:api_key"])
    );
    assert!(!overview.to_string().contains("sk-ant-test-secret"));
    assert_eq!(
        overview["settings"]["llm"]["tasks"]["chat"][0]["provider"],
        "anthropic"
    );

    // Reminder channels and schedule apply live.
    let (status, _) = server
        .act(
            &admin,
            json!({ "action": "put_channel", "name": "phone", "kind": "webhook" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a webhook needs a URL");
    server
        .act_ok(
            &admin,
            json!({ "action": "put_channel", "name": "journal", "kind": "log" }),
        )
        .await;
    server
        .act_ok(
            &admin,
            json!({ "action": "set_reminder_schedule", "tick_seconds": 1 }),
        )
        .await;
    assert_eq!(
        server.service.reminder_tick_period(),
        Some(std::time::Duration::from_secs(1))
    );
    let (_, preferences) = server.get(&alice, "/v1/notifications/preferences").await;
    assert_eq!(preferences["available_channels"], json!(["journal"]));

    // Guard rails.
    let (status, _) = server
        .act(
            &admin,
            json!({ "action": "revoke_token", "token_id": "admin" }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "not the token in use");
    let (status, _) = server
        .act(
            &admin,
            json!({ "action": "remove_principal", "principal_id": "admin" }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "not yourself");
    let (status, _) = server
        .act(&admin, json!({ "action": "put_principal", "principal_id": "admin", "display_name": "Admin", "kind": "user", "admin": false }))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "not the last admin");
    let (status, _) = server
        .act(&admin, json!({ "action": "put_space", "space_id": "nested", "path": state.join("raw/nested") }))
        .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "spaces stay clear of the state"
    );
    let (status, _) = server
        .act(
            &admin,
            json!({ "action": "put_space", "space_id": "private", "path": "/tmp/elsewhere" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a space does not move");
    let (status, _) = server
        .act(&admin, json!({ "action": "no_such_action" }))
        .await;
    assert!(status.is_client_error());

    // Removing a space keeps its repository but ends access to it.
    server
        .act_ok(
            &admin,
            json!({ "action": "put_space", "space_id": "scratch" }),
        )
        .await;
    server
        .act_ok(
            &admin,
            json!({ "action": "remove_space", "space_id": "scratch" }),
        )
        .await;
    assert!(state.join("spaces/scratch/.git").exists());
    let (_, overview) = server.get(&admin, "/v1/admin").await;
    let space_ids: Vec<_> = overview["settings"]["spaces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|space| space["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(space_ids, ["private"]);
    assert!(
        overview["memberships"]
            .as_array()
            .unwrap()
            .iter()
            .all(|membership| membership["space_id"] != "scratch")
    );

    // History and audit.
    let (_, history) = server.get(&admin, "/v1/admin/history?limit=3").await;
    let summaries: Vec<_> = history["revisions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|revision| revision["summary"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(summaries.len(), 3);
    assert!(
        summaries[0].starts_with("Remove space `scratch`"),
        "{summaries:?}"
    );
    assert_eq!(history["revisions"][0]["created_by"], "admin");
    let (_, audit) = server
        .get(&admin, "/v1/admin/audit?outcome=denied&limit=50")
        .await;
    assert!(
        audit["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["operation"] == "administer" && event["principal_id"] == "alice")
    );

    // MCP: the same actions; agents are never admins.
    let reply: Value = server
        .http
        .post(format!("{}/mcp", server.base_url))
        .bearer_auth(&admin)
        .json(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "administer", "arguments": { "action": "put_principal", "principal_id": "helper", "display_name": "Helper", "kind": "agent" } }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(reply["error"].is_null(), "{reply}");
    let (status, _) = server
        .act(&admin, json!({ "action": "put_principal", "principal_id": "helper", "display_name": "Helper", "kind": "agent", "admin": true }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Restart: everything persists, no new admin token, the stored key still works.
    drop(server);
    let (server, admin_token_again) = start(&state).await;
    assert!(admin_token_again.is_none());
    let (_, overview) = server.get(&admin, "/v1/admin").await;
    assert!(
        overview["problems"].as_array().unwrap().is_empty(),
        "{overview}"
    );
    assert_eq!(overview["settings"]["reminders"]["tick_seconds"], 1);
    let (_, search) = server
        .post(&alice, "/v1/search", json!({ "query": "train" }))
        .await;
    assert_eq!(search["hits"][0]["title"], "Use the train");
    drop(server);

    // Recovery: a new admin token replaces the old one.
    let path = MnemosyneService::reset_admin_token(&state).await.unwrap();
    let recovered = read_token(&path);
    assert_ne!(recovered, admin);
    let (server, _) = start(&state).await;
    assert_eq!(
        server.get(&admin, "/v1/session").await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(server.get(&recovered, "/v1/session").await.1["admin"], true);
}

#[tokio::test]
async fn a_first_start_adopts_repositories_already_in_the_spaces_directory() {
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("state");
    mnemosyne_store::SpaceRepository::init_or_open(
        &state.join("spaces/private"),
        mnemosyne_store::Committer::default(),
    )
    .unwrap();
    std::fs::create_dir_all(state.join("spaces/not-a-repository")).unwrap();

    let (server, admin_token) = start(&state).await;
    let admin = read_token(&admin_token.unwrap());
    let (_, overview) = server.get(&admin, "/v1/admin").await;
    let space_ids: Vec<_> = overview["settings"]["spaces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|space| space["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(space_ids, ["private"]);
    assert!(
        overview["revision"]["summary"]
            .as_str()
            .unwrap()
            .contains("adopting")
    );
}

#[tokio::test]
async fn a_new_reminder_schedule_wakes_the_running_scheduler() {
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("state");
    let (server, admin_token) = start(&state).await;
    let admin = read_token(&admin_token.unwrap());
    tokio::spawn(mnemosyne_server::run_reminder_scheduler(
        server.service.clone(),
    ));

    server
        .act_ok(
            &admin,
            json!({ "action": "put_space", "space_id": "private" }),
        )
        .await;
    server
        .act_ok(
            &admin,
            json!({ "action": "put_channel", "name": "journal", "kind": "log" }),
        )
        .await;
    let today = chrono::Utc::now().date_naive().to_string();
    let (status, proposal) = server
        .post(
            &admin,
            "/v1/spaces/private/inbox",
            json!({ "entry_type": "commitment", "title": "Pay rent", "body": "Monthly.", "due": today }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    server
        .post(
            &admin,
            "/v1/spaces/private/inbox/review",
            json!({ "inbox_path": proposal["inbox_path"], "decision": "accept" }),
        )
        .await;
    let response = server
        .http
        .put(format!("{}/v1/notifications/preferences", server.base_url))
        .bearer_auth(&admin)
        .json(&json!({ "channels": ["journal"], "deliver_at": "00:00", "timezone": "UTC" }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    // The scheduler is asleep for the default 300 s; the change wakes it.
    server
        .act_ok(
            &admin,
            json!({ "action": "set_reminder_schedule", "tick_seconds": 1 }),
        )
        .await;
    let mut delivered = false;
    for _ in 0..50 {
        let (_, reminders) = server.get(&admin, "/v1/reminders").await;
        if reminders["reminders"][0]["deliveries"][0]["state"] == "delivered" {
            delivered = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        delivered,
        "a reminder within seconds of the schedule change"
    );
}

#[tokio::test]
async fn spaces_keep_working_after_the_state_directory_moves() {
    let directory = tempfile::tempdir().unwrap();
    let before = directory.path().join("before");
    let after = directory.path().join("after");
    let outside = directory.path().join("outside/legacy");

    let (server, admin_token) = start(&before).await;
    let admin = read_token(&admin_token.unwrap());
    server
        .act_ok(&admin, json!({ "action": "put_space", "space_id": "team" }))
        .await;
    server
        .act_ok(
            &admin,
            json!({ "action": "put_space", "space_id": "legacy", "path": outside }),
        )
        .await;
    let (_, overview) = server.get(&admin, "/v1/admin").await;
    assert_eq!(overview["settings"]["spaces"][0]["path"], "spaces/team");
    assert_eq!(
        overview["settings"]["spaces"][1]["path"],
        outside.to_str().unwrap()
    );
    drop(server);

    // The whole state directory moves, and the outside repository is moved
    // into its `spaces/` folder: both are found again.
    std::fs::rename(&before, &after).unwrap();
    std::fs::rename(&outside, after.join("spaces/legacy")).unwrap();
    let (server, _) = start(&after).await;
    let (_, overview) = server.get(&admin, "/v1/admin").await;
    assert!(
        overview["problems"].as_array().unwrap().is_empty(),
        "{overview}"
    );
    assert_eq!(overview["settings"]["spaces"][1]["path"], "spaces/legacy");
    assert!(
        overview["revision"]["summary"]
            .as_str()
            .unwrap()
            .contains("`legacy`")
    );
    for space in ["team", "legacy"] {
        let (status, proposal) = server
            .post(
                &admin,
                &format!("/v1/spaces/{space}/inbox"),
                json!({ "entry_type": "decision", "title": "Use the train", "body": "Faster than the bus." }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{space}: {proposal}");
    }

    // Re-pointing a space needs a repository at the new place.
    let (status, reply) = server
        .act(
            &admin,
            json!({ "action": "put_space", "space_id": "team", "path": directory.path().join("nowhere") }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        reply["error"]
            .as_str()
            .unwrap()
            .contains("no git repository")
    );
}

#[tokio::test]
async fn entry_types_are_data_and_behaviour_follows_their_options() {
    let directory = tempfile::tempdir().unwrap();
    let (server, admin_token) = start(directory.path()).await;
    let admin = read_token(&admin_token.unwrap());
    server
        .act_ok(&admin, json!({ "action": "put_space", "space_id": "home" }))
        .await;
    let (_, session) = server.get(&admin, "/v1/session").await;
    assert_eq!(
        session["entry_types"].as_array().unwrap().len(),
        10,
        "seeded"
    );

    // A new type with due dates behaves like a commitment; the seeded
    // `commitment` can go.
    server
        .act_ok(
            &admin,
            json!({ "action": "put_entry_type", "name": "chore", "folder": "chores", "description": "Housework", "due_dates": true }),
        )
        .await;
    server
        .act_ok(
            &admin,
            json!({ "action": "remove_entry_type", "name": "commitment" }),
        )
        .await;
    let propose = |entry: Value| server.post(&admin, "/v1/spaces/home/inbox", entry);
    let (status, proposal) = propose(
        json!({ "entry_type": "chore", "title": "Clean the gutters", "body": "Before winter.", "due": "2030-11-01" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{proposal}");
    let (status, _) =
        propose(json!({ "entry_type": "commitment", "title": "Pay rent", "body": "Monthly." }))
            .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "removed type");
    let (status, reply) = propose(
        json!({ "entry_type": "decision", "title": "Use the train", "body": "Faster.", "due": "2030-11-01" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        reply["error"].as_str().unwrap().contains("due dates"),
        "{reply}"
    );

    server
        .post(
            &admin,
            "/v1/spaces/home/inbox/review",
            json!({ "inbox_path": proposal["inbox_path"], "decision": "accept" }),
        )
        .await;
    let (_, commitments) = server.get(&admin, "/v1/commitments").await;
    assert_eq!(commitments["commitments"][0]["title"], "Clean the gutters");
    assert!(
        commitments["commitments"][0]["path"]
            .as_str()
            .unwrap()
            .starts_with("chores/")
    );

    // Every type can go except the last one.
    let (_, session) = server.get(&admin, "/v1/session").await;
    let names: Vec<String> = session["entry_types"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry_type| entry_type["name"].as_str().unwrap().to_owned())
        .collect();
    for name in &names[..names.len() - 1] {
        server
            .act_ok(
                &admin,
                json!({ "action": "remove_entry_type", "name": name }),
            )
            .await;
    }
    let (status, reply) = server
        .act(
            &admin,
            json!({ "action": "remove_entry_type", "name": names.last().unwrap() }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(reply["error"].as_str().unwrap().contains("at least one"));
}

#[tokio::test]
async fn admins_list_the_models_a_provider_offers() {
    let directory = tempfile::tempdir().unwrap();
    let (server, admin_token) = start(directory.path()).await;
    let admin = read_token(&admin_token.unwrap());
    let embeddings_url = fake_embedding_server().await;
    server
        .act_ok(
            &admin,
            json!({ "action": "put_model_provider", "name": "local", "adapter": "openai-compatible", "base_url": embeddings_url }),
        )
        .await;

    let (status, listing) = server.get(&admin, "/v1/admin/providers/local/models").await;
    assert_eq!(status, StatusCode::OK, "{listing}");
    assert_eq!(
        listing,
        json!({ "provider": "local", "models": ["fake-embed"] })
    );
    assert_eq!(
        server
            .get(&admin, "/v1/admin/providers/missing/models")
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        server
            .get(&admin, "/v1/admin/providers/Not%20A%20Name/models")
            .await
            .0,
        StatusCode::BAD_REQUEST
    );

    // People who are not admins cannot ask.
    server
        .act_ok(
            &admin,
            json!({ "action": "put_principal", "principal_id": "anna", "display_name": "Anna", "kind": "user" }),
        )
        .await;
    let issued = server
        .act_ok(
            &admin,
            json!({ "action": "issue_token", "principal_id": "anna", "all_spaces": true, "operations": ["search"] }),
        )
        .await;
    let anna = issued["issued_token"]["secret"].as_str().unwrap();
    assert_eq!(
        server.get(anna, "/v1/admin/providers/local/models").await.0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn every_list_comes_in_pages() {
    let directory = tempfile::tempdir().unwrap();
    let (server, admin_token) = start(directory.path()).await;
    let admin = read_token(&admin_token.unwrap());
    server
        .act_ok(&admin, json!({ "action": "put_space", "space_id": "home" }))
        .await;
    for title in ["First idea", "Second idea", "Third idea"] {
        let (status, _) = server
            .post(
                &admin,
                "/v1/spaces/home/inbox",
                json!({ "entry_type": "decision", "title": title, "body": "An idea about pages." }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    let (_, first) = server.get(&admin, "/v1/spaces/home/inbox?limit=2").await;
    assert_eq!(first["items"].as_array().unwrap().len(), 2);
    assert_eq!(
        first["page"],
        json!({ "offset": 0, "limit": 2, "next_offset": 2 })
    );
    let (_, last) = server
        .get(&admin, "/v1/spaces/home/inbox?limit=2&offset=2")
        .await;
    assert_eq!(last["items"].as_array().unwrap().len(), 1);
    assert_eq!(last["page"]["next_offset"], Value::Null);

    let (_, search) = server
        .post(
            &admin,
            "/v1/search",
            json!({ "query": "idea", "include_inbox": true, "limit": 1, "offset": 1 }),
        )
        .await;
    assert_eq!(search["hits"].as_array().unwrap().len(), 1, "{search}");
    assert_eq!(search["page"]["next_offset"], 2);

    let (_, history) = server.get(&admin, "/v1/admin/history?limit=1").await;
    assert_eq!(history["revisions"].as_array().unwrap().len(), 1);
    assert_eq!(history["page"]["next_offset"], 1);
    let (_, audit) = server.get(&admin, "/v1/admin/audit?limit=3").await;
    assert_eq!(audit["events"].as_array().unwrap().len(), 3);

    for refused in [
        "/v1/spaces/home/inbox?limit=0",
        "/v1/spaces/home/inbox?limit=501",
        "/v1/admin/history?offset=10001",
        "/v1/commitments?limit=-1",
    ] {
        assert_eq!(
            server.get(&admin, refused).await.0,
            StatusCode::BAD_REQUEST,
            "{refused}"
        );
    }
}

#[tokio::test]
async fn the_knowledge_graph_links_entries_in_readable_spaces() {
    let directory = tempfile::tempdir().unwrap();
    let (server, admin_token) = start(directory.path()).await;
    let admin = read_token(&admin_token.unwrap());
    for space in ["home", "work"] {
        server
            .act_ok(&admin, json!({ "action": "put_space", "space_id": space }))
            .await;
    }
    let accept = |space: &'static str, title: &'static str, body: &'static str| {
        let server = &server;
        let admin = admin.clone();
        async move {
            let (status, proposal) = server
                .post(
                    &admin,
                    &format!("/v1/spaces/{space}/inbox"),
                    json!({ "entry_type": "decision", "title": title, "body": body }),
                )
                .await;
            assert_eq!(status, StatusCode::CREATED, "{proposal}");
            let (status, review) = server
                .post(
                    &admin,
                    &format!("/v1/spaces/{space}/inbox/review"),
                    json!({ "inbox_path": proposal["inbox_path"], "decision": "accept" }),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{review}");
        }
    };
    accept(
        "home",
        "Use the train",
        "Faster than [[decisions/skip-the-car]] and see [[timetable]].",
    )
    .await;
    accept("home", "Skip the car", "Parking is expensive.").await;
    accept("work", "Use Turso", "Embedded.").await;

    let (status, graph) = server.get(&admin, "/v1/graph?spaces=home").await;
    assert_eq!(status, StatusCode::OK, "{graph}");
    let ids: Vec<&str> = graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            "home:decisions/skip-the-car.md",
            "home:decisions/use-the-train.md",
            "home:timetable"
        ]
    );
    assert_eq!(graph["nodes"][2]["missing"], true);
    assert_eq!(
        graph["edges"],
        json!([
            { "source": "home:decisions/use-the-train.md", "target": "home:decisions/skip-the-car.md", "kind": "link" },
            { "source": "home:decisions/use-the-train.md", "target": "home:timetable", "kind": "link" }
        ])
    );

    let (_, everything) = server.get(&admin, "/v1/graph").await;
    assert_eq!(everything["spaces"], json!(["home", "work"]));
    assert_eq!(everything["nodes"].as_array().unwrap().len(), 4);

    // Someone without a membership sees nothing of a space.
    server
        .act_ok(&admin, json!({ "action": "put_principal", "principal_id": "anna", "display_name": "Anna", "kind": "user" }))
        .await;
    server
        .act_ok(&admin, json!({ "action": "set_membership", "space_id": "work", "principal_id": "anna", "role": "reader" }))
        .await;
    let issued = server
        .act_ok(&admin, json!({ "action": "issue_token", "principal_id": "anna", "all_spaces": true, "operations": ["read"] }))
        .await;
    let anna = issued["issued_token"]["secret"].as_str().unwrap();
    let (_, hers) = server.get(anna, "/v1/graph").await;
    assert_eq!(hers["spaces"], json!(["work"]));
    assert_eq!(
        server.get(anna, "/v1/graph?spaces=home").await.0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn a_task_falls_back_to_the_next_model_in_its_list() {
    let directory = tempfile::tempdir().unwrap();
    let (server, admin_token) = start(directory.path()).await;
    let admin = read_token(&admin_token.unwrap());
    server
        .act_ok(&admin, json!({ "action": "put_space", "space_id": "home" }))
        .await;
    // Nothing listens on port 9: the first provider always fails.
    server
        .act_ok(
            &admin,
            json!({ "action": "put_model_provider", "name": "down", "adapter": "openai-compatible", "base_url": "http://127.0.0.1:9/v1", "max_retries": 0, "timeout_seconds": 2 }),
        )
        .await;
    let backup_url = fake_embedding_server().await;
    server
        .act_ok(
            &admin,
            json!({ "action": "put_model_provider", "name": "backup", "adapter": "openai-compatible", "base_url": backup_url }),
        )
        .await;
    // A provider on slow hardware may wait as long as the model needs.
    let (status, refused) = server
        .act(
            &admin,
            json!({ "action": "put_model_provider", "name": "backup", "adapter": "openai-compatible", "base_url": backup_url, "no_timeout": true, "timeout_seconds": 5 }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    server
        .act_ok(
            &admin,
            json!({ "action": "put_model_provider", "name": "backup", "adapter": "openai-compatible", "base_url": backup_url, "no_timeout": true }),
        )
        .await;
    let (_, overview) = server.get(&admin, "/v1/admin").await;
    assert!(overview["settings"]["llm"]["providers"]["backup"]["timeout_seconds"].is_null());
    let outcome = server
        .act_ok(
            &admin,
            json!({ "action": "route_task", "task": "chat", "routes": [
                { "provider": "down", "model": "big" },
                { "provider": "backup", "model": "fake-chat" }
            ] }),
        )
        .await;
    assert!(
        outcome["summary"]
            .as_str()
            .unwrap()
            .contains("`down` model `big`, then `backup` model `fake-chat`"),
        "{outcome}"
    );
    let (_, overview) = server.get(&admin, "/v1/admin").await;
    assert_eq!(
        overview["settings"]["llm"]["tasks"]["chat"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let (status, report) = server
        .post(
            &admin,
            "/v1/spaces/home/ingest",
            json!({ "source_kind": "note", "source_reference": "fallback-test", "content": "We decided to take the train." }),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{report}");
    server.service.process_ingest_queue().await.unwrap();
    let job_id = report["job_id"].as_str().unwrap();
    let (_, job) = server
        .get(&admin, &format!("/v1/ingest/jobs/{job_id}"))
        .await;
    assert_eq!(job["state"], "done", "{job}");
    assert_eq!(job["report"]["extracted_by"], "backup/fake-chat");

    // A provider still listed as a fallback stays.
    let (status, _) = server
        .act(
            &admin,
            json!({ "action": "remove_model_provider", "name": "backup" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn links_cross_spaces_only_for_readers_of_both() {
    let directory = tempfile::tempdir().unwrap();
    let (server, admin_token) = start(directory.path()).await;
    let admin = read_token(&admin_token.unwrap());
    for space in ["home", "work"] {
        server
            .act_ok(&admin, json!({ "action": "put_space", "space_id": space }))
            .await;
    }
    for (space, title, body) in [
        ("work", "Use Turso", "Embedded and small."),
        (
            "home",
            "Weekend plan",
            "Read about [[work/decisions/use-turso]] at home.",
        ),
    ] {
        let (_, proposal) = server
            .post(
                &admin,
                &format!("/v1/spaces/{space}/inbox"),
                json!({ "entry_type": "decision", "title": title, "body": body }),
            )
            .await;
        let (status, review) = server
            .post(
                &admin,
                &format!("/v1/spaces/{space}/inbox/review"),
                json!({ "inbox_path": proposal["inbox_path"], "decision": "accept" }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{review}");
    }

    let (_, plan) = server
        .get(&admin, "/v1/spaces/home/entries/decisions/weekend-plan.md")
        .await;
    assert_eq!(plan["outgoing_links"], json!(["work/decisions/use-turso"]));
    assert_eq!(
        plan["links"],
        json!({ "work/decisions/use-turso": "work/decisions/use-turso.md" })
    );
    let (_, turso) = server
        .get(&admin, "/v1/spaces/work/entries/decisions/use-turso.md")
        .await;
    assert_eq!(
        turso["backlinks"],
        json!(["home/decisions/weekend-plan.md"])
    );
    let (_, graph) = server.get(&admin, "/v1/graph").await;
    assert_eq!(
        graph["edges"],
        json!([{ "source": "home:decisions/weekend-plan.md", "target": "work:decisions/use-turso.md", "kind": "link" }])
    );

    // Readers of one space see no links into or out of the other.
    let mut tokens = BTreeMap::new();
    for (person, space) in [("anna", "home"), ("ben", "work")] {
        server
            .act_ok(&admin, json!({ "action": "put_principal", "principal_id": person, "display_name": person, "kind": "user" }))
            .await;
        server
            .act_ok(&admin, json!({ "action": "set_membership", "space_id": space, "principal_id": person, "role": "reader" }))
            .await;
        let issued = server
            .act_ok(&admin, json!({ "action": "issue_token", "principal_id": person, "all_spaces": true, "operations": ["read"] }))
            .await;
        tokens.insert(
            person,
            issued["issued_token"]["secret"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    let (_, plan) = server
        .get(
            &tokens["anna"],
            "/v1/spaces/home/entries/decisions/weekend-plan.md",
        )
        .await;
    assert_eq!(plan["outgoing_links"], json!([]));
    let (_, turso) = server
        .get(
            &tokens["ben"],
            "/v1/spaces/work/entries/decisions/use-turso.md",
        )
        .await;
    assert_eq!(turso["backlinks"], json!([]));
    let (_, graph) = server.get(&tokens["anna"], "/v1/graph").await;
    assert_eq!(graph["edges"], json!([]));
}

#[tokio::test]
async fn restructuring_keeps_every_link_working() {
    let directory = tempfile::tempdir().unwrap();
    let (server, admin_token) = start(directory.path()).await;
    let admin = read_token(&admin_token.unwrap());
    for space in ["home", "work"] {
        server
            .act_ok(&admin, json!({ "action": "put_space", "space_id": space }))
            .await;
    }
    for (space, entry_type, title, body) in [
        ("home", "person", "Sam", "A friend."),
        (
            "home",
            "decision",
            "Weekend plan",
            "Ask [[people/sam]] and [[sam|Sam]] about [[work/decisions/use-turso]]. `[[people/sam]]` stays code.",
        ),
        (
            "work",
            "decision",
            "Use Turso",
            "Planned in [[home/decisions/weekend-plan]].",
        ),
    ] {
        let (_, proposal) = server
            .post(
                &admin,
                &format!("/v1/spaces/{space}/inbox"),
                json!({ "entry_type": entry_type, "title": title, "body": body }),
            )
            .await;
        let (status, review) = server
            .post(
                &admin,
                &format!("/v1/spaces/{space}/inbox/review"),
                json!({ "inbox_path": proposal["inbox_path"], "decision": "accept" }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{review}");
    }
    let body = |space: &'static str, path: &'static str| {
        let server = &server;
        let admin = admin.clone();
        async move {
            let (status, entry) = server
                .get(&admin, &format!("/v1/spaces/{space}/entries/{path}"))
                .await;
            assert_eq!(status, StatusCode::OK, "{space}/{path}: {entry}");
            entry["body"].as_str().unwrap().trim().to_owned()
        }
    };

    // 1. Links are stored in full as soon as they are written.
    assert_eq!(
        body("home", "decisions/weekend-plan.md").await,
        "Ask [[home/people/sam]] and [[home/people/sam|Sam]] about [[work/decisions/use-turso]]. `[[people/sam]]` stays code."
    );

    // 2. Sam moves to work; links to Sam follow.
    let (status, refused) = server
        .act(&admin, json!({ "action": "move_entries", "from": "home", "to": "home", "paths": ["people/sam.md"] }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    server
        .act_ok(&admin, json!({ "action": "move_entries", "from": "home", "to": "work", "paths": ["people/sam.md"] }))
        .await;
    assert_eq!(body("work", "people/sam.md").await, "A friend.");
    assert_eq!(
        server
            .get(&admin, "/v1/spaces/home/entries/people/sam.md")
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert!(
        body("home", "decisions/weekend-plan.md")
            .await
            .starts_with("Ask [[work/people/sam]] and [[work/people/sam|Sam]]")
    );

    // 3. work becomes office: links, folder, memberships and token scopes follow.
    server
        .act_ok(&admin, json!({ "action": "put_principal", "principal_id": "anna", "display_name": "Anna", "kind": "user" }))
        .await;
    server
        .act_ok(&admin, json!({ "action": "set_membership", "space_id": "work", "principal_id": "anna", "role": "reader" }))
        .await;
    let issued = server
        .act_ok(&admin, json!({ "action": "issue_token", "principal_id": "anna", "spaces": ["work"], "operations": ["read"] }))
        .await;
    let anna = issued["issued_token"]["secret"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, _) = server
        .act(
            &admin,
            json!({ "action": "rename_space", "space_id": "work", "new_id": "home" }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    server
        .act_ok(
            &admin,
            json!({ "action": "rename_space", "space_id": "work", "new_id": "office" }),
        )
        .await;
    assert_eq!(
        body("home", "decisions/weekend-plan.md").await,
        "Ask [[office/people/sam]] and [[office/people/sam|Sam]] about [[office/decisions/use-turso]]. `[[people/sam]]` stays code."
    );
    assert!(directory.path().join("spaces/office/.git").is_dir());
    assert!(!directory.path().join("spaces/work").exists());
    let (status, entry) = server
        .get(&anna, "/v1/spaces/office/entries/decisions/use-turso.md")
        .await;
    assert_eq!(status, StatusCode::OK, "{entry}");
    assert_eq!(
        server
            .get(&admin, "/v1/spaces/work/entries/decisions/use-turso.md")
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (_, turso) = server
        .get(&admin, "/v1/spaces/office/entries/decisions/use-turso.md")
        .await;
    assert_eq!(
        turso["backlinks"],
        json!(["home/decisions/weekend-plan.md"])
    );
    let (_, graph) = server.get(&admin, "/v1/graph").await;
    assert_eq!(graph["spaces"], json!(["home", "office"]));
    assert!(
        graph["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|node| node["missing"] == false),
        "{graph}"
    );
}

#[tokio::test]
async fn links_written_before_full_links_are_upgraded_at_start() {
    let directory = tempfile::tempdir().unwrap();
    let (server, admin_token) = start(directory.path()).await;
    let admin = read_token(&admin_token.unwrap());
    server
        .act_ok(&admin, json!({ "action": "put_space", "space_id": "home" }))
        .await;
    drop(server);

    // An entry with short links, as older versions (or a restored backup) left it.
    let repository = mnemosyne_store::SpaceRepository::init_or_open(
        &directory.path().join("spaces/home"),
        mnemosyne_store::Committer::default(),
    )
    .unwrap();
    for (path, text) in [
        (
            "people/sam.md",
            "---\ntype: person\ntitle: Sam\n---\nA friend.\n",
        ),
        (
            "notes/plan.md",
            "---\ntype: decision\ntitle: Plan\n---\nAsk [[sam]] and [[people/sam|Sam]]; see [[ideas/later]].\n",
        ),
    ] {
        let document = mnemosyne_okf::Document::parse(text).unwrap();
        repository
            .write(
                &mnemosyne_store::EntryPath::new(path).unwrap(),
                &document,
                "old entry",
            )
            .unwrap();
    }
    drop(repository);

    let (server, _) = start(directory.path()).await;
    let (_, plan) = server
        .get(&admin, "/v1/spaces/home/entries/notes/plan.md")
        .await;
    assert_eq!(
        plan["body"].as_str().unwrap().trim(),
        "Ask [[home/people/sam]] and [[home/people/sam|Sam]]; see [[home/ideas/later]]."
    );
    drop(server);
    // A second start has nothing left to change and makes no commit.
    let before = git_head(&directory.path().join("spaces/home"));
    let (_server, _) = start(directory.path()).await;
    assert_eq!(git_head(&directory.path().join("spaces/home")), before);
}

fn git_head(repository: &Path) -> String {
    mnemosyne_store::SpaceRepository::init_or_open(
        repository,
        mnemosyne_store::Committer::default(),
    )
    .unwrap()
    .head_revision()
    .unwrap()
}

#[tokio::test]
async fn reminders_set_fire_snooze_and_follow_schedules() {
    use chrono::{DateTime, Duration, Utc};
    let directory = tempfile::tempdir().unwrap();
    let (server, admin_token) = start(directory.path()).await;
    let admin = read_token(&admin_token.unwrap());
    server
        .act_ok(&admin, json!({ "action": "put_space", "space_id": "home" }))
        .await;
    server
        .act_ok(
            &admin,
            json!({ "action": "put_channel", "name": "journal", "kind": "log" }),
        )
        .await;
    let response = server
        .http
        .put(format!("{}/v1/notifications/preferences", server.base_url))
        .bearer_auth(&admin)
        .json(&json!({ "channels": ["journal"], "deliver_at": "00:00", "timezone": "UTC" }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let time = |value: &Value| {
        DateTime::parse_from_rfc3339(value.as_str().unwrap())
            .unwrap()
            .with_timezone(&Utc)
    };

    // A reminder in ten minutes waits, then fires once.
    let (status, oven) = server
        .post(
            &admin,
            "/v1/reminders",
            json!({ "message": "Check the oven", "in": "10m" }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{oven}");
    assert_eq!(oven["repeat"], "once");
    let (_, upcoming) = server.get(&admin, "/v1/reminders/upcoming").await;
    assert_eq!(upcoming["reminders"][0]["title"], "Check the oven");
    let fires_at = time(&oven["next_fire_at"]);
    let report = server
        .service
        .run_reminder_tick(fires_at - Duration::seconds(5))
        .await
        .unwrap();
    assert_eq!(report.new_reminders, 0, "not yet");
    assert_eq!(report.next_wake, Some(fires_at));
    let report = server
        .service
        .run_reminder_tick(fires_at + Duration::seconds(1))
        .await
        .unwrap();
    assert_eq!(report.new_reminders, 1);
    let (_, feed) = server.get(&admin, "/v1/reminders").await;
    let sent = &feed["reminders"][0];
    assert_eq!(sent["kind"], "manual");
    assert_eq!(sent["title"], "Check the oven");
    assert_eq!(sent["deliveries"][0]["channel"], "journal");
    let (_, upcoming) = server.get(&admin, "/v1/reminders/upcoming").await;
    assert!(
        upcoming["reminders"].as_array().unwrap().is_empty(),
        "{upcoming}"
    );

    // Snooze brings it back later; done stops it.
    let event_id = sent["event_id"].as_str().unwrap().to_owned();
    let (status, snoozed) = server
        .post(
            &admin,
            &format!("/v1/reminders/{event_id}/snooze"),
            json!({ "in": "5m" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{snoozed}");
    assert_eq!(snoozed["message"], "Check the oven");
    let (_, feed) = server.get(&admin, "/v1/reminders").await;
    assert!(
        !feed["reminders"][0]["done_at"].is_null(),
        "snoozing marks it done"
    );
    let (status, done) = server
        .post(&admin, &format!("/v1/reminders/{event_id}/done"), json!({}))
        .await;
    assert_eq!(status, StatusCode::OK, "{done}");

    // A repeating reminder, then cancelled.
    let (_, standup) = server
        .post(
            &admin,
            "/v1/reminders",
            json!({ "message": "Stand-up", "cron": "45 9 * * MON-FRI", "timezone": "Asia/Yerevan" }),
        )
        .await;
    assert_eq!(standup["repeat"], "45 9 * * MON-FRI");
    assert_eq!(standup["timezone"], "Asia/Yerevan");
    let reminder_id = standup["reminder_id"].as_str().unwrap();
    let response = server
        .http
        .delete(format!(
            "{}/v1/reminders/upcoming/{reminder_id}",
            server.base_url
        ))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let (_, upcoming) = server.get(&admin, "/v1/reminders/upcoming").await;
    assert!(
        upcoming["reminders"]
            .as_array()
            .unwrap()
            .iter()
            .all(|reminder| reminder["title"] != "Stand-up"),
        "{upcoming}"
    );

    // Requests that cannot work are refused when read.
    for refused in [
        json!({ "message": "x" }),
        json!({ "message": "x", "in": "10m", "at": "2030-01-01T09:00" }),
        json!({ "message": "x", "in": "10s" }),
        json!({ "message": "x", "in": "10m", "timezone": "UTC" }),
        json!({ "message": "x", "cron": "61 * * * *" }),
        json!({ "message": "x", "at": "2001-01-01T09:00" }),
        json!({ "message": "x", "in": "10m", "link": "home/nothing/here" }),
        json!({ "message": "x", "in": "10m", "link": "nothing/here" }),
    ] {
        let (status, reply) = server.post(&admin, "/v1/reminders", refused.clone()).await;
        assert!(status.is_client_error(), "{refused} -> {status} {reply}");
    }

    // An agent working for the admin may set reminders for them; one working
    // for nobody may not even hold the permission.
    for (agent, acts_for) in [("helper", Some("admin")), ("loner", None)] {
        let mut principal = json!({ "action": "put_principal", "principal_id": agent, "display_name": agent, "kind": "agent" });
        if let Some(owner) = acts_for {
            principal["acts_for"] = json!(owner);
        }
        server.act_ok(&admin, principal).await;
    }
    let (status, _) = server
        .act(&admin, json!({ "action": "issue_token", "principal_id": "loner", "all_spaces": true, "operations": ["manage_notifications"] }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let issued = server
        .act_ok(&admin, json!({ "action": "issue_token", "principal_id": "helper", "all_spaces": true, "operations": ["manage_notifications"] }))
        .await;
    let helper = issued["issued_token"]["secret"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, set) = server
        .post(
            &helper,
            "/v1/reminders",
            json!({ "message": "Call Anna", "in": "1h" }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{set}");
    assert_eq!(set["created_by"], "helper");
    let (_, upcoming) = server.get(&admin, "/v1/reminders/upcoming").await;
    assert!(upcoming["reminders"].to_string().contains("Call Anna"));
    let response = server
        .http
        .put(format!("{}/v1/notifications/preferences", server.base_url))
        .bearer_auth(&helper)
        .json(&json!({ "timezone": "UTC" }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "settings stay the user's own"
    );
    let (_, overview) = server.get(&admin, "/v1/admin").await;
    assert_eq!(overview["agent_owners"], json!({ "helper": "admin" }));

    // A routine entry reminds its readers on its schedule.
    let (status, proposal) = server
        .post(
            &admin,
            "/v1/spaces/home/inbox",
            json!({ "entry_type": "routine", "title": "Water the plants", "body": "The big ones too.", "remind": "0 9 * * *" }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{proposal}");
    server
        .post(
            &admin,
            "/v1/spaces/home/inbox/review",
            json!({ "inbox_path": proposal["inbox_path"], "decision": "accept" }),
        )
        .await;
    let (status, _) = server
        .post(
            &admin,
            "/v1/spaces/home/inbox",
            json!({ "entry_type": "decision", "title": "No", "body": "x", "remind": "0 9 * * *" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "only types with schedules");
    let (_, upcoming) = server.get(&admin, "/v1/reminders/upcoming").await;
    let plants = upcoming["reminders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|reminder| reminder["source"] == "schedule")
        .unwrap()
        .clone();
    assert_eq!(plants["title"], "Water the plants");
    assert_eq!(plants["link"], "home/routines/water-the-plants.md");
    let nine = time(&plants["next_fire_at"]);
    let report = server
        .service
        .run_reminder_tick(nine + Duration::minutes(1))
        .await
        .unwrap();
    assert!(report.new_reminders >= 1);
    let (_, feed) = server.get(&admin, "/v1/reminders").await;
    assert!(
        feed["reminders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reminder| reminder["kind"] == "scheduled"
                && reminder["title"] == "Water the plants"),
        "{feed}"
    );
}

#[tokio::test]
async fn the_scheduler_wakes_at_the_delivery_time_for_commitments() {
    use chrono::{Duration, TimeZone, Utc};
    let directory = tempfile::tempdir().unwrap();
    let (server, admin_token) = start(directory.path()).await;
    let admin = read_token(&admin_token.unwrap());
    server
        .act_ok(&admin, json!({ "action": "put_space", "space_id": "home" }))
        .await;
    let response = server
        .http
        .put(format!("{}/v1/notifications/preferences", server.base_url))
        .bearer_auth(&admin)
        .json(&json!({ "deliver_at": "09:00", "timezone": "Asia/Yerevan" }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let noon = Utc.with_ymd_and_hms(2030, 5, 6, 12, 0, 0).unwrap();
    let report = server.service.run_reminder_tick(noon).await.unwrap();
    assert_eq!(
        report.next_wake, None,
        "no commitments, nothing to wake for"
    );

    let due = (noon + Duration::days(3)).date_naive().to_string();
    let (_, proposal) = server
        .post(
            &admin,
            "/v1/spaces/home/inbox",
            json!({ "entry_type": "commitment", "title": "Pay rent", "body": "Monthly.", "due": due }),
        )
        .await;
    server
        .post(
            &admin,
            "/v1/spaces/home/inbox/review",
            json!({ "inbox_path": proposal["inbox_path"], "decision": "accept" }),
        )
        .await;
    let report = server.service.run_reminder_tick(noon).await.unwrap();
    // 09:00 in Yerevan (UTC+4) the next day is 05:00 UTC.
    assert_eq!(
        report.next_wake,
        Some(Utc.with_ymd_and_hms(2030, 5, 7, 5, 0, 0).unwrap())
    );
}

#[tokio::test]
async fn ingest_runs_in_the_background_and_can_be_cancelled() {
    let directory = tempfile::tempdir().unwrap();
    let (server, admin_token) = start(directory.path()).await;
    let admin = read_token(&admin_token.unwrap());
    server
        .act_ok(&admin, json!({ "action": "put_space", "space_id": "home" }))
        .await;
    let model_url = fake_embedding_server().await;
    server
        .act_ok(&admin, json!({ "action": "put_model_provider", "name": "local", "adapter": "openai-compatible", "base_url": model_url }))
        .await;
    server
        .act_ok(&admin, json!({ "action": "route_task", "task": "chat", "routes": [{ "provider": "local", "model": "fake-chat" }] }))
        .await;
    let submit = |reference: &'static str| {
        let server = &server;
        let admin = admin.clone();
        async move {
            let (status, job) = server
                .post(
                    &admin,
                    "/v1/spaces/home/ingest",
                    json!({ "source_kind": "note", "source_reference": reference, "content": "We decided to take the train." }),
                )
                .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{job}");
            job["job_id"].as_str().unwrap().to_owned()
        }
    };

    // A queued job can be cancelled before the worker gets to it.
    let cancelled = submit("first").await;
    let response = server
        .http
        .delete(format!("{}/v1/ingest/jobs/{cancelled}", server.base_url))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let (_, job) = server
        .get(&admin, &format!("/v1/ingest/jobs/{cancelled}"))
        .await;
    assert_eq!(job["state"], "cancelled");
    let response = server
        .http
        .delete(format!("{}/v1/ingest/jobs/{cancelled}", server.base_url))
        .bearer_auth(&admin)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT, "already finished");

    // The worker, as the server runs it, finishes the next one on its own.
    tokio::spawn(mnemosyne_server::run_ingest_worker(server.service.clone()));
    let job_id = submit("second").await;
    let mut state = Value::Null;
    for _ in 0..100 {
        let (_, job) = server
            .get(&admin, &format!("/v1/ingest/jobs/{job_id}"))
            .await;
        state = job["state"].clone();
        if state == "done" {
            assert_eq!(job["report"]["extracted_by"], "local/fake-chat");
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(state, "done");
    let (_, jobs) = server.get(&admin, "/v1/ingest/jobs?space=home").await;
    assert_eq!(jobs["jobs"].as_array().unwrap().len(), 2);
    assert_eq!(jobs["jobs"][0]["job_id"], job_id.as_str(), "newest first");

    // Someone else's job does not exist for you.
    server
        .act_ok(&admin, json!({ "action": "put_principal", "principal_id": "anna", "display_name": "Anna", "kind": "user" }))
        .await;
    server
        .act_ok(&admin, json!({ "action": "set_membership", "space_id": "home", "principal_id": "anna", "role": "editor" }))
        .await;
    let issued = server
        .act_ok(&admin, json!({ "action": "issue_token", "principal_id": "anna", "all_spaces": true, "operations": ["write_inbox"] }))
        .await;
    let anna = issued["issued_token"]["secret"].as_str().unwrap();
    assert_eq!(
        server
            .get(anna, &format!("/v1/ingest/jobs/{job_id}"))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn the_inbox_says_when_a_destination_is_taken() {
    let directory = tempfile::tempdir().unwrap();
    let (server, admin_token) = start(directory.path()).await;
    let admin = read_token(&admin_token.unwrap());
    server
        .act_ok(&admin, json!({ "action": "put_space", "space_id": "home" }))
        .await;
    let propose = |title: &'static str, target: Option<&'static str>| {
        let server = &server;
        let admin = admin.clone();
        async move {
            let mut body = json!({ "entry_type": "project", "title": title, "body": "Notes." });
            if let Some(target) = target {
                body["target_path"] = json!(target);
            }
            let (status, proposal) = server.post(&admin, "/v1/spaces/home/inbox", body).await;
            assert_eq!(status, StatusCode::CREATED, "{proposal}");
            proposal["inbox_path"].as_str().unwrap().to_owned()
        }
    };
    let first = propose("Mnemosyne", None).await;
    let (_, inbox) = server.get(&admin, "/v1/spaces/home/inbox").await;
    assert_eq!(inbox["items"][0]["destination"], "projects/mnemosyne.md");
    assert_eq!(inbox["items"][0]["destination_exists"], false);
    server
        .post(
            &admin,
            "/v1/spaces/home/inbox/review",
            json!({ "inbox_path": first, "decision": "accept" }),
        )
        .await;

    // A second proposal for the same path: flagged, Accept refused, merge works.
    let second = propose("Mnemosyne fix", Some("projects/mnemosyne.md")).await;
    let (_, inbox) = server.get(&admin, "/v1/spaces/home/inbox").await;
    assert_eq!(inbox["items"][0]["destination_exists"], true, "{inbox}");
    let (status, _) = server
        .post(
            &admin,
            "/v1/spaces/home/inbox/review",
            json!({ "inbox_path": second, "decision": "accept" }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, merged) = server
        .post(
            &admin,
            "/v1/spaces/home/inbox/review",
            json!({ "inbox_path": second, "decision": "merge", "merge_into": "projects/mnemosyne.md" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{merged}");

    // Reject is never blocked by a taken destination.
    let third = propose("Mnemosyne again", Some("projects/mnemosyne.md")).await;
    let (status, rejected) = server
        .post(
            &admin,
            "/v1/spaces/home/inbox/review",
            json!({ "inbox_path": third, "decision": "reject" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{rejected}");
    // Archived proposals of the same name do not collide.
    let (_, archived) = server
        .get(
            &admin,
            "/v1/spaces/home/entries/archive/inbox/mnemosyne-2.md",
        )
        .await;
    assert_eq!(archived["title"], "Mnemosyne again", "{archived}");
}
