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

/// Proposes an entry and accepts it at once.
async fn accept(server: &Running, token: &str, entry: Value) -> Value {
    let (status, proposal) = server.post(token, "/v1/inbox", entry).await;
    assert_eq!(status, StatusCode::CREATED, "{proposal}");
    let (status, review) = server
        .post(
            token,
            "/v1/inbox/review",
            json!({ "inbox_path": proposal["inbox_path"], "decision": "accept" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{review}");
    review
}

#[tokio::test]
async fn an_empty_state_directory_is_configured_entirely_through_the_api() {
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("state");

    // First start: the owner token, group-readable only, and an empty vault.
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
    assert!(state.join("vault/.git").is_dir());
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
        json!(["chat", "agent", "embed", "transcribe"])
    );

    // The owner's names.
    let outcome = server
        .act_ok(
            &owner,
            json!({ "action": "set_owner_names", "names": ["Alice", "Ali"] }),
        )
        .await;
    assert_eq!(outcome["revision"], 2);
    let (_, overview) = server.get(&owner, "/v1/admin").await;
    assert_eq!(overview["settings"]["owner_names"], json!(["Alice", "Ali"]));

    accept(
        &server,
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
        .act_ok(&owner, json!({ "action": "route_task", "task": "embed", "routes": [{ "provider": "local", "model": "fake-embed" }] }))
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
        .act(&owner, json!({ "action": "route_task", "task": "chat", "routes": [{ "provider": "anthropic", "model": "claude-opus-5-5" }] }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(
        server.get(&owner, "/v1/admin").await.1["revision"]["revision"],
        revision_before,
        "a refused change writes no revision"
    );
    server
        .act_ok(&owner, json!({ "action": "put_model_provider", "name": "anthropic", "adapter": "anthropic", "api_key": { "set": "sk-ant-test-secret" } }))
        .await;
    server
        .act_ok(&owner, json!({ "action": "route_task", "task": "chat", "routes": [{ "provider": "anthropic", "model": "claude-opus-5-5" }] }))
        .await;
    let (status, _) = server
        .act(
            &owner,
            json!({ "action": "route_task", "task": "private_chat", "routes": [] }),
        )
        .await;
    assert!(status.is_client_error(), "private routes are gone");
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
        overview["settings"]["llm"]["tasks"]["chat"][0]["provider"],
        "anthropic"
    );

    // Reminder channels and schedule apply live.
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
    assert_eq!(
        summaries[0], "Change the reminder schedule",
        "{summaries:?}"
    );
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

/// Writes entries into a repository as an earlier build left them.
fn seed_repository(root: &Path, entries: &[(&str, &str)]) {
    let repository =
        mnemosyne_store::Vault::init_or_open(root, mnemosyne_store::Committer::default()).unwrap();
    for (path, text) in entries {
        repository
            .write(
                &mnemosyne_store::EntryPath::new(path).unwrap(),
                &mnemosyne_okf::Document::parse(text).unwrap(),
                "old entry",
            )
            .unwrap();
    }
}

#[tokio::test]
async fn the_one_space_of_an_earlier_build_becomes_the_vault() {
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("admin.token"), "mnem_earlier_owner_token\n").unwrap();
    seed_repository(
        &state.join("spaces/private"),
        &[
            (
                "people/sam.md",
                "---\ntype: person\ntitle: Sam\n---\nA friend.\n",
            ),
            (
                "notes/plan.md",
                "---\ntype: decision\ntitle: Plan\n---\nAsk [[private/people/sam]] and [[private/people/sam|Sam]]; see [[ideas/later]].\n",
            ),
            (
                "archive/inbox/sam-again.md",
                "---\ntype: person\ntitle: Sam again\nstatus: archived\nmerged_into: people/sam.md\n---\nAlso a neighbour.\n",
            ),
            (
                "archive/inbox/rejected.md",
                "---\ntype: person\ntitle: Nobody\nstatus: archived\n---\nRejected.\n",
            ),
        ],
    );

    let (server, written) = start(&state).await;
    assert!(written.is_none(), "the earlier token stays the owner's");
    let owner = "mnem_earlier_owner_token";
    assert!(state.join("vault/.git").is_dir());
    assert!(!state.join("spaces").exists());
    let (status, plan) = server.get(owner, "/v1/entries/entries/notes/plan.md").await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(
        plan["body"].as_str().unwrap().trim(),
        "Ask [[entries/people/sam]] and [[entries/people/sam|Sam]]; see [[ideas/later]]."
    );
    let (_, sam) = server.get(owner, "/v1/entries/entries/people/sam.md").await;
    assert_eq!(sam["backlinks"], json!(["entries/notes/plan.md"]));
    // Entries moved under `entries/`; the root keeps only the service's own.
    assert!(!state.join("vault/people").exists());
    // Copies of merged proposals go; rejected proposals stay archived.
    assert!(!state.join("vault/archive/inbox/sam-again.md").exists());
    assert!(state.join("vault/archive/inbox/rejected.md").exists());
    drop(server);

    // A second start has nothing left to change and makes no commit.
    let before = git_head(&state.join("vault"));
    let (_server, _) = start(&state).await;
    assert_eq!(git_head(&state.join("vault")), before);
}

#[tokio::test]
async fn several_spaces_must_be_merged_by_hand_first() {
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("state");
    for space in ["home", "work"] {
        seed_repository(
            &state.join("spaces").join(space),
            &[("notes/a.md", "---\ntype: note\ntitle: A\n---\nA.\n")],
        );
    }
    let refused = MnemosyneService::open(&state, ServiceOptions::default()).await;
    let Err(error) = refused else {
        panic!("several spaces were taken as one vault");
    };
    assert!(error.to_string().contains("one vault"), "{error}");
    assert!(state.join("spaces/home/.git").is_dir(), "nothing was moved");
}

fn git_head(repository: &Path) -> String {
    mnemosyne_store::Vault::init_or_open(repository, mnemosyne_store::Committer::default())
        .unwrap()
        .head_revision()
        .unwrap()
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
    accept(
        &server,
        &owner,
        json!({ "entry_type": "commitment", "title": "Pay rent", "body": "Monthly.", "due": today }),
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

    // The scheduler is asleep for the default 300 s; the change wakes it.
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
async fn the_vault_keeps_working_after_the_state_directory_moves() {
    let directory = tempfile::tempdir().unwrap();
    let before = directory.path().join("before");
    let after = directory.path().join("after");

    let (server, token_path) = start(&before).await;
    let owner = read_token(&token_path.unwrap());
    accept(
        &server,
        &owner,
        json!({ "entry_type": "decision", "title": "Use the train", "body": "Faster than the bus." }),
    )
    .await;
    drop(server);

    std::fs::rename(&before, &after).unwrap();
    let (server, _) = start(&after).await;
    let (_, overview) = server.get(&owner, "/v1/admin").await;
    assert!(
        overview["problems"].as_array().unwrap().is_empty(),
        "{overview}"
    );
    let (status, entry) = server
        .get(&owner, "/v1/entries/entries/decisions/use-the-train.md")
        .await;
    assert_eq!(status, StatusCode::OK, "{entry}");
}

#[tokio::test]
async fn entry_types_are_data_and_behaviour_follows_their_options() {
    let directory = tempfile::tempdir().unwrap();
    let (server, token_path) = start(directory.path()).await;
    let owner = read_token(&token_path.unwrap());
    let (_, session) = server.get(&owner, "/v1/session").await;
    assert_eq!(
        session["entry_types"].as_array().unwrap().len(),
        10,
        "seeded"
    );

    // Types carry no behaviour: a date belongs to a reminder, whatever
    // the type, and the seeded `commitment` can go.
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
            json!({ "action": "put_entry_type", "name": "chore", "folder": "chores", "description": "Housework" }),
        )
        .await;
    server
        .act_ok(
            &owner,
            json!({ "action": "remove_entry_type", "name": "commitment" }),
        )
        .await;
    let propose = |entry: Value| server.post(&owner, "/v1/inbox", entry);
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
        json!({ "entry_type": "decision", "title": "Use the train", "body": "Faster.", "remind": "0 9 * * *" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    let (status, _) = propose(
        json!({ "entry_type": "chore", "title": "Gutters", "body": "x", "assignee": "Bob" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "assignees are gone");

    server
        .post(
            &owner,
            "/v1/inbox/review",
            json!({ "inbox_path": proposal["inbox_path"], "decision": "accept" }),
        )
        .await;
    let (_, upcoming) = server.get(&owner, "/v1/reminders/upcoming").await;
    assert_eq!(upcoming["reminders"][0]["title"], "Clean the gutters");
    assert_eq!(upcoming["reminders"][0]["due"], "2030-11-01");
    assert!(
        upcoming["reminders"][0]["link"]
            .as_str()
            .unwrap()
            .starts_with("entries/chores/")
    );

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
        let (status, _) = server
            .post(
                &owner,
                "/v1/inbox",
                json!({ "entry_type": "decision", "title": title, "body": "An idea about pages." }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    let (_, first) = server.get(&owner, "/v1/inbox?limit=2").await;
    assert_eq!(first["items"].as_array().unwrap().len(), 2);
    assert_eq!(
        first["page"],
        json!({ "offset": 0, "limit": 2, "next_offset": 2 })
    );
    let (_, last) = server.get(&owner, "/v1/inbox?limit=2&offset=2").await;
    assert_eq!(last["items"].as_array().unwrap().len(), 1);
    assert_eq!(last["page"]["next_offset"], Value::Null);

    let (_, search) = server
        .post(
            &owner,
            "/v1/search",
            json!({ "query": "idea", "include_inbox": true, "limit": 1, "offset": 1 }),
        )
        .await;
    assert_eq!(search["hits"].as_array().unwrap().len(), 1, "{search}");
    assert_eq!(search["page"]["next_offset"], 2);

    let (_, history) = server.get(&owner, "/v1/admin/history?limit=1").await;
    assert_eq!(history["revisions"].as_array().unwrap().len(), 1);

    for refused in [
        "/v1/inbox?limit=0",
        "/v1/inbox?limit=501",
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
    for (title, body) in [
        (
            "Use the train",
            "Faster than [[entries/decisions/skip-the-car]] and see [[timetable]].",
        ),
        ("Skip the car", "Parking is expensive."),
    ] {
        accept(
            &server,
            &owner,
            json!({ "entry_type": "decision", "title": title, "body": body }),
        )
        .await;
    }

    let (status, graph) = server.get(&owner, "/v1/graph").await;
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
            "entries/decisions/skip-the-car.md",
            "entries/decisions/use-the-train.md",
            "timetable"
        ]
    );
    assert_eq!(graph["nodes"][2]["missing"], true);
    assert_eq!(
        graph["edges"],
        json!([
            { "source": "entries/decisions/use-the-train.md", "target": "entries/decisions/skip-the-car.md" },
            { "source": "entries/decisions/use-the-train.md", "target": "timetable" }
        ])
    );
    assert_eq!(
        server.get(&owner, "/v1/graph?spaces=home").await.0,
        StatusCode::BAD_REQUEST,
        "spaces are gone"
    );
}

#[tokio::test]
async fn links_by_file_name_are_written_out_and_lead_to_their_entry() {
    let directory = tempfile::tempdir().unwrap();
    let (server, token_path) = start(directory.path()).await;
    let owner = read_token(&token_path.unwrap());
    for (entry_type, title, body) in [
        ("person", "Sam", "A friend."),
        ("decision", "Use Turso", "Embedded and small."),
        (
            "decision",
            "Weekend plan",
            "Ask [[sam]] and [[entries/people/sam|Sam]] about [[use-turso]]; see [[entries/ideas/later]]. `[[sam]]` stays code.",
        ),
    ] {
        accept(
            &server,
            &owner,
            json!({ "entry_type": entry_type, "title": title, "body": body }),
        )
        .await;
    }

    let (_, plan) = server
        .get(&owner, "/v1/entries/entries/decisions/weekend-plan.md")
        .await;
    assert_eq!(
        plan["body"].as_str().unwrap().trim(),
        "Ask [[entries/people/sam]] and [[entries/people/sam|Sam]] about [[entries/decisions/use-turso]]; see [[entries/ideas/later]]. `[[sam]]` stays code."
    );
    assert_eq!(
        plan["links"],
        json!({
            "entries/decisions/use-turso": "entries/decisions/use-turso.md",
            "entries/ideas/later": "entries/ideas/later.md",
            "entries/people/sam": "entries/people/sam.md"
        })
    );
    let (_, sam) = server
        .get(&owner, "/v1/entries/entries/people/sam.md")
        .await;
    assert_eq!(
        sam["backlinks"],
        json!(["entries/decisions/weekend-plan.md"])
    );
}

#[tokio::test]
async fn a_task_falls_back_to_the_next_model_in_its_list() {
    let directory = tempfile::tempdir().unwrap();
    let (server, token_path) = start(directory.path()).await;
    let owner = read_token(&token_path.unwrap());
    // Nothing listens on port 9: the first provider always fails.
    server
        .act_ok(
            &owner,
            json!({ "action": "put_model_provider", "name": "down", "adapter": "openai-compatible", "base_url": "http://127.0.0.1:9/v1", "max_retries": 0, "timeout_seconds": 2 }),
        )
        .await;
    let backup_url = fake_embedding_server().await;
    // A provider on slow hardware may wait as long as the model needs.
    let (status, refused) = server
        .act(
            &owner,
            json!({ "action": "put_model_provider", "name": "backup", "adapter": "openai-compatible", "base_url": backup_url, "no_timeout": true, "timeout_seconds": 5 }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    server
        .act_ok(
            &owner,
            json!({ "action": "put_model_provider", "name": "backup", "adapter": "openai-compatible", "base_url": backup_url, "no_timeout": true }),
        )
        .await;
    let (_, overview) = server.get(&owner, "/v1/admin").await;
    assert!(overview["settings"]["llm"]["providers"]["backup"]["timeout_seconds"].is_null());
    let outcome = server
        .act_ok(
            &owner,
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

    let (status, report) = server
        .post(
            &owner,
            "/v1/ingest",
            json!({ "source_kind": "note", "source_reference": "fallback-test", "content": "We decided to take the train." }),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{report}");
    server.service.process_ingest_queue().await.unwrap();
    let job_id = report["job_id"].as_str().unwrap();
    let (_, job) = server
        .get(&owner, &format!("/v1/ingest/jobs/{job_id}"))
        .await;
    assert_eq!(job["state"], "done", "{job}");
    assert_eq!(job["report"]["extracted_by"], "backup/fake-chat");

    // A provider still listed as a fallback stays.
    let (status, _) = server
        .act(
            &owner,
            json!({ "action": "remove_model_provider", "name": "backup" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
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
    let (_, upcoming) = server.get(&owner, "/v1/reminders/upcoming").await;
    assert!(
        upcoming["reminders"].as_array().unwrap().is_empty(),
        "{upcoming}"
    );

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
    assert_eq!(snoozed["message"], "Check the oven");
    let (_, feed) = server.get(&owner, "/v1/reminders").await;
    assert!(
        !feed["reminders"][0]["done_at"].is_null(),
        "snoozing marks it done"
    );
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
    assert_eq!(standup["timezone"], "Asia/Yerevan");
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
    let (_, upcoming) = server.get(&owner, "/v1/reminders/upcoming").await;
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
        json!({ "message": "x", "in": "10m", "link": "nothing/here" }),
    ] {
        let (status, reply) = server.post(&owner, "/v1/reminders", refused.clone()).await;
        assert!(status.is_client_error(), "{refused} -> {status} {reply}");
    }

    // A link names an entry by its path.
    let (status, linked) = server
        .post(
            &owner,
            "/v1/reminders",
            json!({ "message": "Call about the plants", "in": "1h", "link": "entries/routines/water-the-plants" }),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "not written yet: {linked}");

    // A routine's schedule is a reminder linked to its entry.
    let (status, proposal) = server
        .post(
            &owner,
            "/v1/inbox",
            json!({ "entry_type": "routine", "title": "Water the plants", "body": "The big ones too." }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{proposal}");
    server
        .post(
            &owner,
            "/v1/inbox/review",
            json!({ "inbox_path": proposal["inbox_path"], "decision": "accept" }),
        )
        .await;
    let (status, _) = server
        .post(
            &owner,
            "/v1/inbox",
            json!({ "entry_type": "decision", "title": "No", "body": "x", "remind": "0 9 * * *" }),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "entries hold no schedules");
    let (status, schedule) = server
        .post(
            &owner,
            "/v1/reminders",
            json!({ "message": "Water the plants", "cron": "0 9 * * *", "link": "entries/routines/water-the-plants.md" }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{schedule}");
    let (_, upcoming) = server
        .get(
            &owner,
            "/v1/reminders/upcoming?link=entries/routines/water-the-plants.md",
        )
        .await;
    let plants = upcoming["reminders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|reminder| reminder["repeat"] == "0 9 * * *")
        .unwrap()
        .clone();
    assert_eq!(plants["title"], "Water the plants");
    assert_eq!(plants["link"], "entries/routines/water-the-plants.md");
    let (status, linked) = server
        .post(
            &owner,
            "/v1/reminders",
            json!({ "message": "Call about the plants", "in": "1h", "link": "water-the-plants" }),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{linked}");
    assert_eq!(linked["link"], "entries/routines/water-the-plants.md");
    let nine = time(&plants["next_fire_at"]);
    let report = server
        .service
        .run_reminder_tick(nine + Duration::minutes(1))
        .await
        .unwrap();
    assert!(report.new_reminders >= 1);
    let (_, feed) = server.get(&owner, "/v1/reminders").await;
    assert!(
        feed["reminders"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reminder| reminder["kind"] == "manual"
                && reminder["title"] == "Water the plants"),
        "{feed}"
    );
}

#[tokio::test]
async fn the_scheduler_wakes_at_the_delivery_time_for_commitments() {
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
    assert_eq!(
        report.next_wake, None,
        "no commitments, nothing to wake for"
    );

    let due = (noon + Duration::days(3)).date_naive().to_string();
    let (_, proposal) = server
        .post(
            &owner,
            "/v1/inbox",
            json!({ "entry_type": "commitment", "title": "Pay rent", "body": "Monthly.", "due": due }),
        )
        .await;
    server
        .post(
            &owner,
            "/v1/inbox/review",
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
    let (server, token_path) = start(directory.path()).await;
    let owner = read_token(&token_path.unwrap());
    let model_url = fake_embedding_server().await;
    server
        .act_ok(&owner, json!({ "action": "put_model_provider", "name": "local", "adapter": "openai-compatible", "base_url": model_url }))
        .await;
    server
        .act_ok(&owner, json!({ "action": "route_task", "task": "chat", "routes": [{ "provider": "local", "model": "fake-chat" }] }))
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

    // A queued job can be cancelled before the worker gets to it.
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

    // The worker, as the server runs it, finishes the next one on its own.
    tokio::spawn(mnemosyne_server::run_ingest_worker(server.service.clone()));
    let job_id = submit("second").await;
    let mut state = Value::Null;
    for _ in 0..100 {
        let (_, job) = server
            .get(&owner, &format!("/v1/ingest/jobs/{job_id}"))
            .await;
        state = job["state"].clone();
        if state == "done" {
            assert_eq!(job["report"]["extracted_by"], "local/fake-chat");
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(state, "done");
    let (_, jobs) = server.get(&owner, "/v1/ingest/jobs").await;
    assert_eq!(jobs["jobs"].as_array().unwrap().len(), 2);
    assert_eq!(jobs["jobs"][0]["job_id"], job_id.as_str(), "newest first");
}

#[tokio::test]
async fn the_inbox_says_when_a_destination_is_taken() {
    let directory = tempfile::tempdir().unwrap();
    let (server, token_path) = start(directory.path()).await;
    let owner = read_token(&token_path.unwrap());
    let propose = |title: &'static str, target: Option<&'static str>| {
        let server = &server;
        let owner = owner.clone();
        async move {
            let mut body = json!({ "entry_type": "project", "title": title, "body": "Notes." });
            if let Some(target) = target {
                body["target_path"] = json!(target);
            }
            let (status, proposal) = server.post(&owner, "/v1/inbox", body).await;
            assert_eq!(status, StatusCode::CREATED, "{proposal}");
            proposal["inbox_path"].as_str().unwrap().to_owned()
        }
    };
    let first = propose("Mnemosyne", None).await;
    let (_, inbox) = server.get(&owner, "/v1/inbox").await;
    assert_eq!(
        inbox["items"][0]["destination"],
        "entries/projects/mnemosyne.md"
    );
    assert_eq!(inbox["items"][0]["destination_exists"], false);
    server
        .post(
            &owner,
            "/v1/inbox/review",
            json!({ "inbox_path": first, "decision": "accept" }),
        )
        .await;

    // A second proposal for the same path: flagged, Accept refused, merge works.
    let second = propose("Mnemosyne fix", Some("entries/projects/mnemosyne.md")).await;
    let (_, inbox) = server.get(&owner, "/v1/inbox").await;
    assert_eq!(inbox["items"][0]["destination_exists"], true, "{inbox}");
    let (status, _) = server
        .post(
            &owner,
            "/v1/inbox/review",
            json!({ "inbox_path": second, "decision": "accept" }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, merged) = server
        .post(
            &owner,
            "/v1/inbox/review",
            json!({ "inbox_path": second, "decision": "merge", "merge_into": "entries/projects/mnemosyne.md" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{merged}");
    assert_eq!(
        server.get(&owner, &format!("/v1/entries/{second}")).await.0,
        StatusCode::NOT_FOUND,
        "a merged proposal leaves no copy"
    );

    // Reject is never blocked by a taken destination.
    for title in ["Mnemosyne again", "Mnemosyne once more"] {
        let rejected_path = propose(title, Some("entries/projects/mnemosyne.md")).await;
        let (status, rejected) = server
            .post(
                &owner,
                "/v1/inbox/review",
                json!({ "inbox_path": rejected_path, "decision": "reject" }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{rejected}");
    }
    // Archived proposals of the same name do not collide.
    let (_, archived) = server
        .get(&owner, "/v1/entries/archive/inbox/mnemosyne-2.md")
        .await;
    assert_eq!(archived["title"], "Mnemosyne once more", "{archived}");
}

impl Running {
    async fn patch(&self, token: &str, path: &str, body: Value) -> (StatusCode, Value) {
        let response = self
            .http
            .patch(format!("{}/v1/entries/{path}", self.base_url))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    async fn delete(&self, token: &str, path: &str) -> (StatusCode, Value) {
        let response = self
            .http
            .delete(format!("{}/v1/entries/{path}", self.base_url))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }
}

#[tokio::test]
async fn entries_are_edited_moved_archived_and_deleted_with_their_links() {
    use chrono::{Duration, Utc};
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
    let today = Utc::now().date_naive().to_string();
    for entry in [
        json!({ "entry_type": "person", "title": "Sam", "body": "A friend.", "extra": { "nickname": "sammy" } }),
        json!({ "entry_type": "commitment", "title": "Call Sam", "body": "About [[sam]].", "due": today }),
        json!({ "entry_type": "decision", "title": "Plan", "body": "Ask [[sam]] and [[entries/people/sam|Sam]]. `[[entries/people/sam]]` stays code." }),
    ] {
        accept(&server, &owner, entry).await;
    }

    // Fields change, and `null` removes optional ones.
    let (status, edited) = server
        .patch(
            &owner,
            "entries/people/sam.md",
            json!({ "title": "Sam Smith", "stale_after": "2030-01-01", "author": "me", "sources": ["met at work"], "extra": { "nickname": null, "team": "firmware" } }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    assert_eq!(edited["path"], "entries/people/sam.md");
    let (_, sam) = server
        .get(&owner, "/v1/entries/entries/people/sam.md")
        .await;
    assert_eq!(sam["title"], "Sam Smith");
    assert_eq!(sam["stale_after"], "2030-01-01");
    assert_eq!(sam["sources"], json!(["met at work"]));
    assert_eq!(sam["extra"]["team"], "firmware");
    assert!(sam["extra"].get("nickname").is_none(), "{sam}");
    let (status, _) = server
        .patch(
            &owner,
            "entries/people/sam.md",
            json!({ "stale_after": null }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, sam) = server
        .get(&owner, "/v1/entries/entries/people/sam.md")
        .await;
    assert!(sam["stale_after"].is_null());

    // What cannot work is refused before anything changes.
    for (refused, expected) in [
        (json!({}), StatusCode::BAD_REQUEST),
        (json!({ "colour": "blue" }), StatusCode::BAD_REQUEST),
        (
            json!({ "extra": { "status": "x" } }),
            StatusCode::BAD_REQUEST,
        ),
        (json!({ "due": "2030-01-01" }), StatusCode::BAD_REQUEST),
        (json!({ "entry_type": "nothing" }), StatusCode::BAD_REQUEST),
        (json!({ "status": "inbox" }), StatusCode::BAD_REQUEST),
        (json!({ "path": "inbox/sam.md" }), StatusCode::BAD_REQUEST),
        (json!({ "path": "archive/sam.md" }), StatusCode::BAD_REQUEST),
        (
            json!({ "path": "entries/decisions/plan.md" }),
            StatusCode::CONFLICT,
        ),
    ] {
        let (status, reply) = server
            .patch(&owner, "entries/people/sam.md", refused.clone())
            .await;
        assert_eq!(status, expected, "{refused} -> {reply}");
    }
    let (status, _) = server
        .patch(&owner, "entries/people/nobody.md", json!({ "title": "x" }))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, proposal) = server
        .post(
            &owner,
            "/v1/inbox",
            json!({ "entry_type": "decision", "title": "Later", "body": "Maybe." }),
        )
        .await;
    let inbox_path = proposal["inbox_path"].as_str().unwrap();
    let (status, _) = server
        .patch(&owner, inbox_path, json!({ "title": "Sooner" }))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "proposals are reviewed");

    // A reminder is recorded for the commitment before it moves.
    let report = server
        .service
        .run_reminder_tick(Utc::now() + Duration::minutes(1))
        .await
        .unwrap();
    assert_eq!(report.new_reminders, 1);

    // Renaming rewrites every link to the entry; code stays as written.
    let (status, moved) = server
        .patch(
            &owner,
            "entries/people/sam.md",
            json!({ "path": "entries/people/sam-smith.md" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{moved}");
    assert_eq!(
        moved["relinked"],
        json!([
            "entries/commitments/call-sam.md",
            "entries/decisions/plan.md"
        ])
    );
    let (_, plan) = server
        .get(&owner, "/v1/entries/entries/decisions/plan.md")
        .await;
    assert_eq!(
        plan["body"].as_str().unwrap().trim(),
        "Ask [[entries/people/sam-smith]] and [[entries/people/sam-smith|Sam]]. `[[entries/people/sam]]` stays code."
    );
    assert_eq!(
        server
            .get(&owner, "/v1/entries/entries/people/sam.md")
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let (_, sam) = server
        .get(&owner, "/v1/entries/entries/people/sam-smith.md")
        .await;
    assert_eq!(
        sam["backlinks"],
        json!([
            "entries/commitments/call-sam.md",
            "entries/decisions/plan.md"
        ])
    );

    // A moved commitment keeps its reminders: nothing fires twice.
    let (_, moved) = server
        .patch(
            &owner,
            "entries/commitments/call-sam.md",
            json!({ "path": "entries/commitments/call-sam-smith.md", "title": "Call Sam Smith" }),
        )
        .await;
    assert_eq!(moved["reminders_moved"], 1, "{moved}");
    let report = server
        .service
        .run_reminder_tick(Utc::now() + Duration::minutes(2))
        .await
        .unwrap();
    assert_eq!(report.new_reminders, 0, "already reminded");

    // Archiving moves the entry under archive/; making it active brings it back.
    let (status, archived) = server
        .patch(
            &owner,
            "entries/decisions/plan.md",
            json!({ "status": "archived" }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{archived}");
    assert_eq!(archived["path"], "archive/entries/decisions/plan.md");
    let (status, _) = server
        .patch(
            &owner,
            "archive/entries/decisions/plan.md",
            json!({ "status": "stale" }),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "archived entries come back as active"
    );
    let (_, restored) = server
        .patch(
            &owner,
            "archive/entries/decisions/plan.md",
            json!({ "status": "active" }),
        )
        .await;
    assert_eq!(restored["path"], "entries/decisions/plan.md");
    assert_eq!(restored["status"], "active");

    // Deleting says which links now lead nowhere; index.md stays.
    let (status, deleted) = server.delete(&owner, "entries/people/sam-smith.md").await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    assert_eq!(
        deleted["dangling_links_from"],
        json!([
            "entries/commitments/call-sam-smith.md",
            "entries/decisions/plan.md"
        ])
    );
    assert_eq!(
        server
            .get(&owner, "/v1/entries/entries/people/sam-smith.md")
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let (_, graph) = server.get(&owner, "/v1/graph").await;
    assert!(
        graph["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|node| node["id"] == "entries/people/sam-smith" && node["missing"] == true),
        "{graph}"
    );
    assert_eq!(
        server.delete(&owner, "index.md").await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        server.delete(&owner, "entries/people/sam-smith.md").await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        server
            .patch(&owner, "index.md", json!({ "body": "# My vault\n" }))
            .await
            .0,
        StatusCode::BAD_REQUEST,
        "index.md is not an entry"
    );
}
