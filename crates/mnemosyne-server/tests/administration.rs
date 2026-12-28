//! The production path: a server opened on an empty state directory writes
//! the owner token, and everything else (models, reminder channels, entry
//! types, owner names) is configured through the admin API, takes effect at
//! once, and survives a restart.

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

    async fn patch(&self, token: &str, entry_id: &str, body: Value) -> (StatusCode, Value) {
        let response = self
            .http
            .patch(format!("{}/v1/entries/{entry_id}", self.base_url))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    async fn delete(&self, token: &str, entry_id: &str, hard: bool) -> (StatusCode, Value) {
        let suffix = if hard { "?hard=true" } else { "" };
        let response = self
            .http
            .delete(format!("{}/v1/entries/{entry_id}{suffix}", self.base_url))
            .bearer_auth(token)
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

    async fn create_entry(&self, token: &str, entry: Value) -> Value {
        let (status, created) = self.post(token, "/v1/entries", entry).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        created
    }
}

/// A loopback OpenAI-compatible server: `/v1/models` lists one model and
/// `/v1/embeddings` answers with the hashing test embedder.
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

    // First start: the owner token, group-readable only, and memory.turso.
    let (server, token_path) = start(&state).await;
    let token_path = token_path.expect("first start writes the owner token");
    assert_eq!(token_path, state.join("admin.token"));
    let mode = std::fs::metadata(&token_path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o640);
    assert_eq!(
        std::fs::metadata(state.join("master.key"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert!(state.join("memory.turso").is_file());
    let owner = read_token(&token_path);

    let (status, session) = server.get(&owner, "/v1/session").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(session["reminders_available"], true);
    let (status, _) = server.get("mnem_not_the_owner", "/v1/session").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (_, overview) = server.get(&owner, "/v1/admin").await;
    assert_eq!(overview["revision"]["revision"], 1);
    assert_eq!(overview["settings"]["owner_names"], json!([]));
    assert_eq!(
        overview["catalog"]["tasks"],
        json!([
            "capture",
            "plan",
            "ask",
            "analyze",
            "agent",
            "vision",
            "transcribe",
            "embed"
        ])
    );

    let outcome = server
        .act_ok(
            &owner,
            json!({ "action": "set_owner_names", "names": ["Alice", "Ali"] }),
        )
        .await;
    assert_eq!(outcome["revision"], 2);
    let (_, overview) = server.get(&owner, "/v1/admin").await;
    assert_eq!(overview["settings"]["owner_names"], json!(["Alice", "Ali"]));

    server
        .create_entry(
            &owner,
            json!({ "entry_type": "decision", "title": "Use the train", "body": "Faster than the bus." }),
        )
        .await;

    // Malformed actions are refused with a JSON error naming the problem.
    let (status, refused) = server
        .act(
            &owner,
            json!({ "action": "put_channel", "name": "journal", "kind": "log", "url": "https://x.org" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(refused["code"], "bad_request");
    assert!(
        refused["error"].as_str().unwrap().contains("takes no URL"),
        "{refused}"
    );
    for gone in [
        json!({ "action": "put_space", "space_id": "family" }),
        json!({ "action": "issue_token", "principal_id": "anna", "all_spaces": true, "operations": ["read"] }),
        json!({ "action": "no_such_action" }),
    ] {
        let (status, _) = server.act(&owner, gone.clone()).await;
        assert!(status.is_client_error(), "{gone} -> {status}");
    }
    let (status, _) = server
        .act(
            "mnem_not_the_owner",
            json!({ "action": "set_owner_names", "names": ["Mallory"] }),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Models: an embedder re-indexes; a provider that cannot be built is refused.
    let embeddings_url = fake_embedding_server().await;
    server
        .act_ok(
            &owner,
            json!({ "action": "put_model_provider", "name": "local", "adapter": "openai-compatible", "base_url": embeddings_url }),
        )
        .await;
    server
        .act_ok(
            &owner,
            json!({ "action": "route_task", "task": "embed", "targets": [{ "provider": "local", "model": "fake-embed" }] }),
        )
        .await;
    let (_, search) = server
        .post(&owner, "/v1/search", json!({ "query": "train" }))
        .await;
    assert_eq!(search["hits"][0]["title"], "Use the train");

    server
        .act_ok(
            &owner,
            json!({ "action": "put_model_provider", "name": "anthropic", "adapter": "anthropic" }),
        )
        .await;
    let revision_before = server.get(&owner, "/v1/admin").await.1["revision"]["revision"].clone();
    let (status, refused) = server
        .act(&owner, json!({ "action": "route_task", "task": "capture", "targets": [{ "provider": "anthropic", "model": "claude-opus-5-5" }] }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(
        server.get(&owner, "/v1/admin").await.1["revision"]["revision"],
        revision_before,
        "a refused change writes no revision"
    );
    server
        .act_ok(&owner, json!({ "action": "put_model_provider", "name": "anthropic", "adapter": "anthropic", "allow_sensitive": true, "api_key": { "set": "sk-ant-test-secret" } }))
        .await;
    server
        .act_ok(&owner, json!({ "action": "route_task", "task": "capture", "targets": [{ "provider": "anthropic", "model": "claude-opus-5-5" }] }))
        .await;
    let (status, _) = server
        .act(
            &owner,
            json!({ "action": "remove_model_provider", "name": "anthropic" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a routed provider stays");

    let (_, overview) = server.get(&owner, "/v1/admin").await;
    assert_eq!(
        overview["stored_secrets"],
        json!(["provider:anthropic:api_key"])
    );
    assert!(!overview.to_string().contains("sk-ant-test-secret"));
    assert_eq!(
        overview["settings"]["llm"]["providers"]["anthropic"]["allow_sensitive"],
        true
    );
    assert_eq!(
        overview["settings"]["llm"]["tasks"]["capture"][0]["provider"],
        "anthropic"
    );

    // Clearing a route with an empty `targets` list leaves it unconfigured.
    server
        .act_ok(
            &owner,
            json!({ "action": "route_task", "task": "capture", "targets": [] }),
        )
        .await;
    let (_, cleared) = server.get(&owner, "/v1/admin").await;
    assert!(cleared["settings"]["llm"]["tasks"].get("capture").is_none());
    server
        .act_ok(&owner, json!({ "action": "route_task", "task": "capture", "targets": [{ "provider": "anthropic", "model": "claude-opus-5-5" }] }))
        .await;

    let (status, _) = server
        .act(
            &owner,
            json!({ "action": "put_channel", "name": "phone", "kind": "webhook" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "a webhook needs a URL");
    server
        .act_ok(
            &owner,
            json!({ "action": "put_channel", "name": "journal", "kind": "log" }),
        )
        .await;
    server
        .act_ok(
            &owner,
            json!({ "action": "set_reminder_schedule", "tick_seconds": 1 }),
        )
        .await;
    assert_eq!(
        server.service.reminder_tick_period(),
        Some(std::time::Duration::from_secs(1))
    );
    let (_, preferences) = server.get(&owner, "/v1/notifications/preferences").await;
    assert_eq!(preferences["available_channels"], json!(["journal"]));

    // History.
    let (_, history) = server.get(&owner, "/v1/admin/history?limit=3").await;
    let summaries: Vec<_> = history["revisions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|revision| revision["summary"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(summaries.len(), 3);
    assert_eq!(summaries[0], "Change the reminder schedule");
    assert_eq!(history["revisions"][0]["created_by"], "owner");

    // MCP: the same actions.
    let reply: Value = server
        .http
        .post(format!("{}/mcp", server.base_url))
        .bearer_auth(&owner)
        .json(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "administer", "arguments": { "action": "set_owner_names", "names": ["Alice"] } }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(reply["error"].is_null(), "{reply}");

    // Restart: everything persists, no new token, the stored key still works.
    drop(server);
    let (server, token_again) = start(&state).await;
    assert!(token_again.is_none());
    let (_, overview) = server.get(&owner, "/v1/admin").await;
    assert!(
        overview["problems"].as_array().unwrap().is_empty(),
        "{overview}"
    );
    assert_eq!(overview["settings"]["reminders"]["tick_seconds"], 1);
    assert_eq!(overview["settings"]["owner_names"], json!(["Alice"]));
    let (_, search) = server
        .post(&owner, "/v1/search", json!({ "query": "train" }))
        .await;
    assert_eq!(search["hits"][0]["title"], "Use the train");
    drop(server);

    // Recovery: a new token replaces the old one.
    let path = MnemosyneService::reset_admin_token(&state).await.unwrap();
    let recovered = read_token(&path);
    assert_ne!(recovered, owner);
    let (server, _) = start(&state).await;
    assert_eq!(
        server.get(&owner, "/v1/session").await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        server.get(&recovered, "/v1/session").await.0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_new_reminder_schedule_wakes_the_running_scheduler() {
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("state");
    let (server, token_path) = start(&state).await;
    let owner = read_token(&token_path.unwrap());
    tokio::spawn(mnemosyne_server::run_reminder_scheduler(
        server.service.clone(),
    ));

    server
        .act_ok(
            &owner,
            json!({ "action": "put_channel", "name": "journal", "kind": "log" }),
        )
        .await;
    let today = chrono::Utc::now().date_naive().to_string();
    let rent = server
        .create_entry(
            &owner,
            json!({ "entry_type": "project", "title": "Pay rent", "body": "Monthly." }),
        )
        .await;
    server
        .post(
            &owner,
            "/v1/reminders",
            json!({ "message": "Pay rent", "due": today, "link": rent["entry_id"] }),
        )
        .await;

    let response = server
        .http
        .put(format!("{}/v1/notifications/preferences", server.base_url))
        .bearer_auth(&owner)
        .json(&json!({ "channels": ["journal"], "deliver_at": "00:00", "timezone": "UTC" }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    server
        .act_ok(
            &owner,
            json!({ "action": "set_reminder_schedule", "tick_seconds": 1 }),
        )
        .await;
    let mut delivered = false;
    for _ in 0..50 {
        let (_, reminders) = server.get(&owner, "/v1/reminders").await;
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
async fn memory_store_keeps_working_after_the_state_directory_moves() {
    let directory = tempfile::tempdir().unwrap();
    let before = directory.path().join("before");
    let after = directory.path().join("after");

    let (server, token_path) = start(&before).await;
    let owner = read_token(&token_path.unwrap());
    let created = server
        .create_entry(
            &owner,
            json!({ "entry_type": "decision", "title": "Use the train", "body": "Faster than the bus." }),
        )
        .await;
    let entry_id = created["entry_id"].as_str().unwrap().to_owned();
    drop(server);

    std::fs::rename(&before, &after).unwrap();
    let (server, _) = start(&after).await;
    let (_, overview) = server.get(&owner, "/v1/admin").await;
    assert!(
        overview["problems"].as_array().unwrap().is_empty(),
        "{overview}"
    );
    let (status, entry) = server.get(&owner, &format!("/v1/entries/{entry_id}")).await;
    assert_eq!(status, StatusCode::OK, "{entry}");
    assert_eq!(entry["title"], "Use the train");
}

#[tokio::test]
async fn entry_types_are_data_and_behaviour_follows_their_options() {
    let directory = tempfile::tempdir().unwrap();
    let (server, token_path) = start(directory.path()).await;
    let owner = read_token(&token_path.unwrap());
    let (_, session) = server.get(&owner, "/v1/session").await;
    assert_eq!(
        session["entry_types"].as_array().unwrap().len(),
        11,
        "v2 seed entry types"
    );

    let (status, _) = server
        .act(
            &owner,
            json!({ "action": "put_entry_type", "name": "chore", "folder": "chores", "description": "Housework", "due_dates": true }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "no such option any more");
    server
        .act_ok(
            &owner,
            json!({
                "action": "put_entry_type",
                "name": "chore",
                "folder": "chores",
                "description": "Housework",
                "identifiable": false,
                "tracked_fields": []
            }),
        )
        .await;
    server
        .act_ok(
            &owner,
            json!({ "action": "remove_entry_type", "name": "concept" }),
        )
        .await;

    let created = server
        .create_entry(
            &owner,
            json!({ "entry_type": "chore", "title": "Clean the gutters", "body": "Before winter." }),
        )
        .await;
    assert_eq!(created["entry_type"], "chore");
    assert_eq!(created["is_entity"], false);

    let (status, _) = server
        .post(
            &owner,
            "/v1/entries",
            json!({ "entry_type": "concept", "title": "Removed", "body": "Nope." }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "removed type");

    // Every type can go except the last one.
    let (_, session) = server.get(&owner, "/v1/session").await;
    let names: Vec<String> = session["entry_types"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry_type| entry_type["name"].as_str().unwrap().to_owned())
        .collect();
    for name in &names[..names.len() - 1] {
        server
            .act_ok(
                &owner,
                json!({ "action": "remove_entry_type", "name": name }),
            )
            .await;
    }
    let (status, reply) = server
        .act(
            &owner,
            json!({ "action": "remove_entry_type", "name": names.last().unwrap() }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(reply["error"].as_str().unwrap().contains("at least one"));
}

#[tokio::test]
async fn the_owner_lists_the_models_a_provider_offers() {
    let directory = tempfile::tempdir().unwrap();
    let (server, token_path) = start(directory.path()).await;
    let owner = read_token(&token_path.unwrap());
    let embeddings_url = fake_embedding_server().await;
    server
        .act_ok(
            &owner,
            json!({ "action": "put_model_provider", "name": "local", "adapter": "openai-compatible", "base_url": embeddings_url }),
        )
        .await;

    let (status, listing) = server.get(&owner, "/v1/admin/providers/local/models").await;
    assert_eq!(status, StatusCode::OK, "{listing}");
    assert_eq!(
        listing,
        json!({ "provider": "local", "models": ["fake-embed"] })
    );
    assert_eq!(
        server
            .get(&owner, "/v1/admin/providers/missing/models")
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        server
            .get(&owner, "/v1/admin/providers/Not%20A%20Name/models")
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        server
            .get("mnem_not_the_owner", "/v1/admin/providers/local/models")
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn every_list_comes_in_pages() {
    let directory = tempfile::tempdir().unwrap();
    let (server, token_path) = start(directory.path()).await;
    let owner = read_token(&token_path.unwrap());
    for title in ["First idea", "Second idea", "Third idea"] {
        server
            .create_entry(
                &owner,
                json!({ "entry_type": "decision", "title": title, "body": "An idea about pages." }),
            )
            .await;
    }

    let (_, search) = server
        .post(
            &owner,
            "/v1/search",
            json!({ "query": "idea", "limit": 1, "offset": 1 }),
        )
        .await;
    assert_eq!(search["hits"].as_array().unwrap().len(), 1, "{search}");
    assert_eq!(search["page"]["next_offset"], 2);

    let (_, history) = server.get(&owner, "/v1/admin/history?limit=1").await;
    assert_eq!(history["revisions"].as_array().unwrap().len(), 1);

    for refused in [
        "/v1/admin/history?limit=0",
        "/v1/admin/history?limit=501",
        "/v1/admin/history?offset=10001",
        "/v1/reminders/upcoming?limit=-1",
        "/v1/reminders/upcoming?spaces=home",
    ] {
        assert_eq!(
            server.get(&owner, refused).await.0,
            StatusCode::BAD_REQUEST,
            "{refused}"
        );
    }
}

#[tokio::test]
async fn the_knowledge_graph_links_entries() {
    let directory = tempfile::tempdir().unwrap();
    let (server, token_path) = start(directory.path()).await;
    let owner = read_token(&token_path.unwrap());

    let skip = server
        .create_entry(
            &owner,
            json!({ "entry_type": "decision", "title": "Skip the car", "body": "Parking is expensive." }),
        )
        .await;
    let skip_id = skip["entry_id"].as_str().unwrap().to_owned();

    let train = server
        .create_entry(
            &owner,
            json!({
                "entry_type": "decision",
                "title": "Use the train",
                "body": format!("Faster than [[{skip_id}]] and see [[timetable]]."),
            }),
        )
        .await;
    let train_id = train["entry_id"].as_str().unwrap().to_owned();

    let (status, graph) = server.get(&owner, "/v1/graph").await;
    assert_eq!(status, StatusCode::OK, "{graph}");
    let nodes = graph["nodes"].as_array().unwrap();
    assert!(
        nodes
            .iter()
            .any(|node| node["id"] == "timetable" && node["missing"] == true),
        "{graph}"
    );
    assert!(
        nodes
            .iter()
            .any(|node| node["id"] == skip_id && node["missing"] == false),
        "{graph}"
    );
    assert!(
        nodes
            .iter()
            .any(|node| node["id"] == train_id && node["missing"] == false),
        "{graph}"
    );

    let edges = graph["edges"].as_array().unwrap();
    assert!(
        edges.contains(&json!({ "source": train_id, "target": skip_id, "link_kind": "wikilink" }))
    );
    assert!(
        edges.contains(
            &json!({ "source": train_id, "target": "timetable", "link_kind": "wikilink" })
        )
    );

    assert_eq!(
        server.get(&owner, "/v1/graph?spaces=home").await.0,
        StatusCode::BAD_REQUEST,
        "spaces are gone"
    );
}

#[tokio::test]
async fn ingest_jobs_queue_and_can_be_cancelled() {
    let directory = tempfile::tempdir().unwrap();
    let (server, token_path) = start(directory.path()).await;
    let owner = read_token(&token_path.unwrap());
    let model_url = fake_embedding_server().await;
    server
        .act_ok(&owner, json!({ "action": "put_model_provider", "name": "local", "adapter": "openai-compatible", "base_url": model_url }))
        .await;
    server
        .act_ok(&owner, json!({ "action": "route_task", "task": "capture", "targets": [{ "provider": "local", "model": "fake-chat" }] }))
        .await;

    let submit = |reference: &'static str| {
        let server = &server;
        let owner = owner.clone();
        async move {
            let (status, job) = server
                .post(
                    &owner,
                    "/v1/ingest",
                    json!({ "source_kind": "note", "source_reference": reference, "content": "We decided to take the train." }),
                )
                .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{job}");
            job["job_id"].as_str().unwrap().to_owned()
        }
    };

    let cancelled = submit("first").await;
    let response = server
        .http
        .delete(format!("{}/v1/ingest/jobs/{cancelled}", server.base_url))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let (_, job) = server
        .get(&owner, &format!("/v1/ingest/jobs/{cancelled}"))
        .await;
    assert_eq!(job["state"], "cancelled");

    let response = server
        .http
        .delete(format!("{}/v1/ingest/jobs/{cancelled}", server.base_url))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT, "already finished");

    let _second = submit("second").await;
    let (_, jobs) = server.get(&owner, "/v1/ingest/jobs").await;
    assert_eq!(jobs["jobs"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn reminders_set_fire_snooze_and_follow_schedules() {
    use chrono::{DateTime, Duration, Utc};
    let directory = tempfile::tempdir().unwrap();
    let (server, token_path) = start(directory.path()).await;
    let owner = read_token(&token_path.unwrap());
    server
        .act_ok(
            &owner,
            json!({ "action": "put_channel", "name": "journal", "kind": "log" }),
        )
        .await;
    let response = server
        .http
        .put(format!("{}/v1/notifications/preferences", server.base_url))
        .bearer_auth(&owner)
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
            &owner,
            "/v1/reminders",
            json!({ "message": "Check the oven", "in": "10m" }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{oven}");
    assert_eq!(oven["repeat"], "once");
    let (_, upcoming) = server.get(&owner, "/v1/reminders/upcoming").await;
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
    let (_, feed) = server.get(&owner, "/v1/reminders").await;
    let sent = &feed["reminders"][0];
    assert_eq!(sent["kind"], "manual");
    assert_eq!(sent["title"], "Check the oven");
    assert_eq!(sent["deliveries"][0]["channel"], "journal");

    // Snooze brings it back later; done stops it.
    let event_id = sent["event_id"].as_str().unwrap().to_owned();
    let (status, snoozed) = server
        .post(
            &owner,
            &format!("/v1/reminders/{event_id}/snooze"),
            json!({ "in": "5m" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{snoozed}");
    let (status, done) = server
        .post(&owner, &format!("/v1/reminders/{event_id}/done"), json!({}))
        .await;
    assert_eq!(status, StatusCode::OK, "{done}");

    // A repeating reminder, then cancelled.
    let (_, standup) = server
        .post(
            &owner,
            "/v1/reminders",
            json!({ "message": "Stand-up", "cron": "45 9 * * MON-FRI", "timezone": "Asia/Yerevan" }),
        )
        .await;
    assert_eq!(standup["repeat"], "45 9 * * MON-FRI");
    let reminder_id = standup["reminder_id"].as_str().unwrap();
    let response = server
        .http
        .delete(format!(
            "{}/v1/reminders/upcoming/{reminder_id}",
            server.base_url
        ))
        .bearer_auth(&owner)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    // Requests that cannot work are refused.
    for refused in [
        json!({ "message": "x" }),
        json!({ "message": "x", "in": "10m", "at": "2030-01-01T09:00" }),
        json!({ "message": "x", "in": "10s" }),
        json!({ "message": "x", "in": "10m", "timezone": "UTC" }),
        json!({ "message": "x", "cron": "61 * * * *" }),
        json!({ "message": "x", "at": "2001-01-01T09:00" }),
        json!({ "message": "x", "in": "10m", "link": "missing-slug" }),
    ] {
        let (status, reply) = server.post(&owner, "/v1/reminders", refused.clone()).await;
        assert!(status.is_client_error(), "{refused} -> {status} {reply}");
    }

    // Linking by EntryId or slug.
    let plants = server
        .create_entry(
            &owner,
            json!({
                "entry_type": "project",
                "title": "Water the plants",
                "slug": "water-the-plants",
                "body": "The big ones too."
            }),
        )
        .await;
    let plants_id = plants["entry_id"].as_str().unwrap().to_owned();
    let (status, schedule) = server
        .post(
            &owner,
            "/v1/reminders",
            json!({ "message": "Water the plants", "cron": "0 9 * * *", "link": plants_id }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{schedule}");
    let (_, upcoming) = server
        .get(&owner, &format!("/v1/reminders/upcoming?link={plants_id}"))
        .await;
    assert_eq!(upcoming["reminders"][0]["link"], plants_id);

    let (status, linked) = server
        .post(
            &owner,
            "/v1/reminders",
            json!({ "message": "Call about the plants", "in": "1h", "link": "water-the-plants" }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{linked}");
    assert_eq!(linked["link"], plants_id);
}

#[tokio::test]
async fn the_scheduler_wakes_at_the_delivery_time_for_deadlines() {
    use chrono::{Duration, TimeZone, Utc};
    let directory = tempfile::tempdir().unwrap();
    let (server, token_path) = start(directory.path()).await;
    let owner = read_token(&token_path.unwrap());
    let response = server
        .http
        .put(format!("{}/v1/notifications/preferences", server.base_url))
        .bearer_auth(&owner)
        .json(&json!({ "deliver_at": "09:00", "timezone": "Asia/Yerevan" }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let noon = Utc.with_ymd_and_hms(2030, 5, 6, 12, 0, 0).unwrap();
    let report = server.service.run_reminder_tick(noon).await.unwrap();
    assert_eq!(report.next_wake, None);

    let rent = server
        .create_entry(
            &owner,
            json!({ "entry_type": "project", "title": "Pay rent", "body": "Monthly." }),
        )
        .await;
    let due = (Utc::now() + Duration::days(3)).date_naive().to_string();
    let (status, created) = server
        .post(
            &owner,
            "/v1/reminders",
            json!({ "message": "Pay rent", "due": due, "link": rent["entry_id"] }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let report = server.service.run_reminder_tick(Utc::now()).await.unwrap();
    assert!(report.next_wake.is_some());
}

#[tokio::test]
async fn entries_are_edited_archived_restored_and_hard_forgotten() {
    let directory = tempfile::tempdir().unwrap();
    let (server, token_path) = start(directory.path()).await;
    let owner = read_token(&token_path.unwrap());

    let sam = server
        .create_entry(
            &owner,
            json!({
                "entry_type": "person",
                "title": "Sam",
                "body": "A friend.",
                "fields": { "nickname": "sammy" }
            }),
        )
        .await;
    let sam_id = sam["entry_id"].as_str().unwrap().to_owned();

    let plan = server
        .create_entry(
            &owner,
            json!({
                "entry_type": "decision",
                "title": "Plan",
                "body": format!("Ask [[{sam_id}|Sam]].")
            }),
        )
        .await;
    let plan_id = plan["entry_id"].as_str().unwrap().to_owned();

    // Fields change, and `null` removes optional ones.
    let (status, edited) = server
        .patch(
            &owner,
            &sam_id,
            json!({
                "title": "Sam Smith",
                "stale_after": "2030-01-01",
                "author": "me",
                "sources": ["met at work"],
                "fields": { "nickname": null, "team": "firmware" }
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    assert_eq!(edited["title"], "Sam Smith");
    assert_eq!(edited["stale_after"], "2030-01-01");
    assert_eq!(edited["sources"], json!(["met at work"]));
    assert_eq!(edited["fields"]["team"], "firmware");
    assert!(edited["fields"].get("nickname").is_none(), "{edited}");

    let (status, _) = server
        .patch(&owner, &sam_id, json!({ "stale_after": null }))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, fetched) = server.get(&owner, &format!("/v1/entries/{sam_id}")).await;
    assert!(fetched["stale_after"].is_null());

    // Invalid updates are refused before anything changes.
    for (refused, expected) in [
        (json!({}), StatusCode::BAD_REQUEST),
        (json!({ "colour": "blue" }), StatusCode::BAD_REQUEST),
        (json!({ "entry_type": "nothing" }), StatusCode::BAD_REQUEST),
        (json!({ "status": "inbox" }), StatusCode::BAD_REQUEST),
    ] {
        let (status, reply) = server.patch(&owner, &sam_id, refused.clone()).await;
        assert_eq!(status, expected, "{refused} -> {reply}");
    }
    assert_eq!(
        server
            .patch(
                &owner,
                "ent_01ARZ3NDEKTSV4RRFFQ69G5FAV",
                json!({ "title": "x" }),
            )
            .await
            .0,
        StatusCode::NOT_FOUND
    );

    // Archiving sets `status: archived`; archived -> stale is conflict; archived -> active restores.
    let (status, archived) = server
        .patch(&owner, &plan_id, json!({ "status": "archived" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{archived}");
    assert_eq!(archived["status"], "archived");
    assert_eq!(
        server
            .patch(&owner, &plan_id, json!({ "status": "stale" }))
            .await
            .0,
        StatusCode::CONFLICT
    );
    let (status, restored) = server
        .patch(&owner, &plan_id, json!({ "status": "active" }))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(restored["status"], "active");

    // Default DELETE archives; `?hard=true` hard-forgets and reports dangling links.
    let (status, archived_del) = server.delete(&owner, &sam_id, false).await;
    assert_eq!(status, StatusCode::OK, "{archived_del}");
    assert_eq!(archived_del["mode"], "archived");

    let (status, forgotten) = server.delete(&owner, &sam_id, true).await;
    assert_eq!(status, StatusCode::OK, "{forgotten}");
    assert_eq!(forgotten["mode"], "hard_forgotten");
    assert_eq!(forgotten["dangling_links_from"], json!([plan_id]));
    assert_eq!(
        server.get(&owner, &format!("/v1/entries/{sam_id}")).await.0,
        StatusCode::NOT_FOUND
    );
    let (_, graph) = server.get(&owner, "/v1/graph").await;
    assert!(
        graph["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|node| node["id"] == sam_id && node["missing"] == true),
        "{graph}"
    );
}
