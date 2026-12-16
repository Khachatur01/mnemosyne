use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::sync::Arc;

use chrono::NaiveDate;
use mnemosyne_cli::{
    CliCommitmentsFilter, CliCompleteCommitmentRequest, CliPage, CliProposalOutcome,
    CliReviewDecision, CliReviewInboxRequest, CliSearchRequest, CliWriteInboxRequest,
    MnemosyneRestClient,
};
use mnemosyne_core::{ClaimAttribution, SpaceId};
use mnemosyne_okf::{Document, Frontmatter};
use mnemosyne_policy::{
    AuditOutcome, AuditQuery, Operation, PrincipalKind, SpaceRole, hash_token_secret,
};
use mnemosyne_server::{
    MembershipConfig, MnemosyneService, PrincipalConfig, ServerConfig, SpaceConfig, TokenConfig,
    build_router,
};
use mnemosyne_store::{Committer, EntryPath, SpaceRepository};
use reqwest::Client;
use serde_json::{Value, json};
use tokio::net::TcpListener;

const TOKEN_ALICE_SPACE_A: &str = "mem_alice_owner_space_a_secret_0001";
const TOKEN_ALICE_READONLY_A: &str = "mem_alice_readonly_space_a_secret_0002";
const TOKEN_AGENT_SPACE_A: &str = "mem_claude_agent_space_a_secret_0003";
const TOKEN_BOB_SPACE_B: &str = "mem_bob_owner_space_b_secret_0004";
const TOKEN_REVOKABLE_A: &str = "mem_temporary_space_a_secret_0005";

struct RunningTestServer {
    base_url: String,
    config: ServerConfig,
    service: Arc<MnemosyneService>,
    _temp_dir: tempfile::TempDir,
}

fn seed_entry(entry_type: &str, title: &str, body: &str, due: Option<&str>) -> Document {
    let mut frontmatter = Frontmatter::new(entry_type);
    frontmatter.title = Some(title.to_owned());
    frontmatter.status = Some("active".to_owned());
    frontmatter.sources = vec!["seed:fixture".to_owned()];
    if let Some(due_date) = due {
        frontmatter.extra.insert(
            "due".to_owned(),
            serde_yaml_ng::Value::String(due_date.to_owned()),
        );
    }
    Document::new(frontmatter, body)
}

async fn start_test_server() -> RunningTestServer {
    let temp_dir = tempfile::tempdir().unwrap();
    let root = temp_dir.path();

    let space_a_id = SpaceId::new("space-a").unwrap();
    let space_b_id = SpaceId::new("space-b").unwrap();
    let space_a_path = root.join("repos/space-a");
    let space_b_path = root.join("repos/space-b");

    // Pre-populate both spaces as independent git repositories outside any shared tree.
    {
        let repo_a = SpaceRepository::init_or_open(&space_a_path, Committer::default()).unwrap();
        repo_a
            .write(
                &EntryPath::new("people/sam.md").unwrap(),
                &seed_entry(
                    "person",
                    "Sam Karapetyan",
                    "Collaborates on [[projects/atlas]] architecture.\n",
                    None,
                ),
                "Seed Sam in space-a",
            )
            .unwrap();
        repo_a
            .write(
                &EntryPath::new("commitments/existing-a.md").unwrap(),
                &seed_entry(
                    "commitment",
                    "Review space-a design notes",
                    "Send feedback to [[people/sam]].\n",
                    Some("2027-01-10"),
                ),
                "Seed commitment in space-a",
            )
            .unwrap();

        let repo_b = SpaceRepository::init_or_open(&space_b_path, Committer::default()).unwrap();
        repo_b
            .write(
                &EntryPath::new("secrets/roadmap.md").unwrap(),
                &seed_entry(
                    "decision",
                    "Confidential Space-B Acquisition",
                    "Project Zephyr secret details strictly inside space-b.\n",
                    None,
                ),
                "Seed confidential note in space-b",
            )
            .unwrap();
        repo_b
            .write(
                &EntryPath::new("commitments/secret-b-commitment.md").unwrap(),
                &seed_entry(
                    "commitment",
                    "Sign Space-B NDA",
                    "Confidential Space-B legal deliverable.\n",
                    Some("2027-01-05"),
                ),
                "Seed confidential commitment in space-b",
            )
            .unwrap();
    }

    let token_file_bob = root.join("secrets/bob.token");
    fs::create_dir_all(token_file_bob.parent().unwrap()).unwrap();
    fs::write(&token_file_bob, format!("{TOKEN_BOB_SPACE_B}\n")).unwrap();

    let config = ServerConfig {
        listen_addr: "127.0.0.1:0".parse().unwrap(),
        index_db_path: root.join("state/index.turso"),
        policy_db_path: root.join("state/policy.turso"),
        raw_archive_path: Some(root.join("state/raw")),
        committer_name: "memory-test".to_owned(),
        committer_email: "memory-test@localhost".to_owned(),
        spaces: vec![
            SpaceConfig {
                id: space_a_id.clone(),
                path: space_a_path,
                sensitive: false,
                owner_names: Vec::new(),
            },
            SpaceConfig {
                id: space_b_id.clone(),
                path: space_b_path,
                sensitive: false,
                owner_names: Vec::new(),
            },
        ],
        principals: vec![
            PrincipalConfig {
                id: "alice".to_owned(),
                display_name: "Alice".to_owned(),
                kind: PrincipalKind::User,
            },
            PrincipalConfig {
                id: "bob".to_owned(),
                display_name: "Bob".to_owned(),
                kind: PrincipalKind::User,
            },
            PrincipalConfig {
                id: "claude-agent".to_owned(),
                display_name: "Claude Agent".to_owned(),
                kind: PrincipalKind::Agent,
            },
        ],
        memberships: vec![
            MembershipConfig {
                space: space_a_id.clone(),
                principal: "alice".to_owned(),
                role: SpaceRole::owner(),
            },
            MembershipConfig {
                space: space_a_id.clone(),
                principal: "claude-agent".to_owned(),
                role: SpaceRole::agent_only(),
            },
            MembershipConfig {
                space: space_b_id.clone(),
                principal: "bob".to_owned(),
                role: SpaceRole::owner(),
            },
        ],
        tokens: vec![
            TokenConfig {
                id: "tok-alice-a".to_owned(),
                principal: "alice".to_owned(),
                description: Some("Alice owner token for space-a".to_owned()),
                token_hash: Some(hash_token_secret(TOKEN_ALICE_SPACE_A).unwrap()),
                token_file: None,
                raw_token: None,
                spaces: BTreeSet::from([space_a_id.clone()]),
                operations: Operation::all(),
            },
            TokenConfig {
                id: "tok-alice-readonly-a".to_owned(),
                principal: "alice".to_owned(),
                description: Some("Alice read-only token for space-a".to_owned()),
                token_hash: Some(hash_token_secret(TOKEN_ALICE_READONLY_A).unwrap()),
                token_file: None,
                raw_token: None,
                spaces: BTreeSet::from([space_a_id.clone()]),
                operations: Operation::read_only(),
            },
            TokenConfig {
                id: "tok-agent-a".to_owned(),
                principal: "claude-agent".to_owned(),
                description: Some("Agent token on space-a".to_owned()),
                token_hash: None,
                token_file: None,
                raw_token: Some(TOKEN_AGENT_SPACE_A.to_owned()),
                spaces: BTreeSet::from([space_a_id.clone()]),
                // Intentionally grant editor_default in token scopes so we also test
                // that the `agent-only` space role blocks `review_inbox`.
                operations: Operation::editor_default(),
            },
            TokenConfig {
                id: "tok-bob-b".to_owned(),
                principal: "bob".to_owned(),
                description: Some("Bob owner token for space-b via token_file".to_owned()),
                token_hash: None,
                token_file: Some(token_file_bob),
                raw_token: None,
                spaces: BTreeSet::from([space_b_id]),
                operations: Operation::all(),
            },
            TokenConfig {
                id: "tok-revocable-a".to_owned(),
                principal: "alice".to_owned(),
                description: Some("Revocable token".to_owned()),
                token_hash: Some(hash_token_secret(TOKEN_REVOKABLE_A).unwrap()),
                token_file: None,
                raw_token: None,
                spaces: BTreeSet::from([space_a_id]),
                operations: Operation::read_only(),
            },
        ],
        notify: Default::default(),
        llm: Default::default(),
        ingest: Default::default(),
    };

    let service = Arc::new(MnemosyneService::from_config(&config).await.unwrap());
    let router = build_router(Arc::clone(&service));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });

    RunningTestServer {
        base_url: format!("http://{local_addr}"),
        config,
        service,
        _temp_dir: temp_dir,
    }
}

#[tokio::test]
async fn space_a_token_cannot_access_space_b_on_any_rest_endpoint() {
    let server = start_test_server().await;
    let space_a = SpaceId::new("space-a").unwrap();
    let space_b = SpaceId::new("space-b").unwrap();

    let client_a = MnemosyneRestClient::new(&server.base_url, TOKEN_ALICE_SPACE_A).unwrap();
    let client_b = MnemosyneRestClient::new(&server.base_url, TOKEN_BOB_SPACE_B).unwrap();
    let raw_http = Client::new();

    // Sanity check: Bob's space-b token CAN read space-b's secret entry.
    let bob_secret = client_b
        .read_entry(&space_b, "secrets/roadmap.md")
        .await
        .unwrap();
    assert_eq!(
        bob_secret.title.as_deref(),
        Some("Confidential Space-B Acquisition")
    );

    // 1. Negative: `POST /v1/search` targeting space-b alone OR `[space-a, space-b]`.
    let err = client_a
        .search(&CliSearchRequest {
            query: "Zephyr".to_owned(),
            spaces: vec![space_b.clone()],
            entry_types: Vec::new(),
            include_inbox: true,
            include_archived: true,
            as_of_date: None,
            limit: None,
            offset: None,
        })
        .await
        .unwrap_err();
    assert_eq!(err.http_status(), Some(403));

    let err = client_a
        .search(&CliSearchRequest {
            query: "Zephyr".to_owned(),
            spaces: vec![space_a.clone(), space_b.clone()],
            entry_types: Vec::new(),
            include_inbox: false,
            include_archived: false,
            as_of_date: None,
            limit: None,
            offset: None,
        })
        .await
        .unwrap_err();
    assert_eq!(err.http_status(), Some(403));

    // Unfiltered search with token A searches ONLY space-a and never leaks space-b.
    let unfiltered = client_a
        .search(&CliSearchRequest {
            query: "Zephyr".to_owned(),
            spaces: Vec::new(),
            entry_types: Vec::new(),
            include_inbox: true,
            include_archived: true,
            as_of_date: None,
            limit: None,
            offset: None,
        })
        .await
        .unwrap();
    assert_eq!(unfiltered.spaces_searched, vec![space_a.clone()]);
    assert!(unfiltered.hits.is_empty());

    // 2. Negative: `GET /v1/spaces/space-b/entries/{*path}` (both existing and missing paths
    //    must return 403 Forbidden so existence of files in space-b is never leaked).
    let err = client_a
        .read_entry(&space_b, "secrets/roadmap.md")
        .await
        .unwrap_err();
    assert_eq!(err.http_status(), Some(403));

    let err = client_a
        .read_entry(&space_b, "does-not-exist.md")
        .await
        .unwrap_err();
    assert_eq!(err.http_status(), Some(403));

    // 3. Negative: `POST /v1/spaces/space-b/inbox` (write to inbox).
    let err = client_a
        .write_inbox(
            &space_b,
            &CliWriteInboxRequest {
                entry_type: "concept".to_owned(),
                title: "Injected note".to_owned(),
                body: "Should never be written to space-b.\n".to_owned(),
                attribution: None,
                sources: Vec::new(),
                target_path: None,
                stale_after: None,
                due: None,
                assignee: None,
                extra: BTreeMap::new(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.http_status(), Some(403));

    // 4. Negative: `GET /v1/spaces/space-b/inbox` (list inbox).
    let err = client_a
        .list_inbox(&space_b, CliPage::default())
        .await
        .unwrap_err();
    assert_eq!(err.http_status(), Some(403));

    // 5. Negative: `POST /v1/spaces/space-b/inbox/review` (review inbox).
    let err = client_a
        .review_inbox(
            &space_b,
            &CliReviewInboxRequest {
                inbox_path: "inbox/anything.md".to_owned(),
                decision: CliReviewDecision::Accept,
                destination_path: None,
                title: None,
                body: None,
                entry_type: None,
                stale_after: None,
                merge_into: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.http_status(), Some(403));

    // 6. Negative: `GET /v1/commitments?spaces=space-b` and `GET /v1/spaces/space-b/commitments`.
    let err = client_a
        .list_commitments(
            std::slice::from_ref(&space_b),
            CliCommitmentsFilter {
                include_inbox: true,
                include_archived: true,
                ..CliCommitmentsFilter::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.http_status(), Some(403));

    let direct_space_b_commitments = raw_http
        .get(format!("{}/v1/spaces/space-b/commitments", server.base_url))
        .bearer_auth(TOKEN_ALICE_SPACE_A)
        .send()
        .await
        .unwrap();
    assert_eq!(direct_space_b_commitments.status().as_u16(), 403);

    // 7. Negative: `POST /v1/spaces/space-b/commitments/complete`.
    let err = client_a
        .complete_commitment(
            &space_b,
            &CliCompleteCommitmentRequest {
                path: "commitments/anything.md".to_owned(),
                completed_on: None,
                reopen: false,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.http_status(), Some(403));

    // Unfiltered commitments with token A returns ONLY space-a commitments.
    let alice_commitments = client_a
        .list_commitments(&[], CliCommitmentsFilter::default())
        .await
        .unwrap();
    assert_eq!(alice_commitments.spaces, vec![space_a.clone()]);
    assert_eq!(alice_commitments.commitments.len(), 1);
    assert_eq!(alice_commitments.commitments[0].space_id, space_a);

    // 7. Authentication, scope, role, and revocation checks:
    let no_auth_res = raw_http
        .get(format!(
            "{}/v1/spaces/space-a/entries/people/sam.md",
            server.base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(no_auth_res.status().as_u16(), 401);

    let readonly_client =
        MnemosyneRestClient::new(&server.base_url, TOKEN_ALICE_READONLY_A).unwrap();
    assert!(
        readonly_client
            .read_entry(&space_a, "people/sam.md")
            .await
            .is_ok()
    );
    let write_with_readonly = readonly_client
        .write_inbox(
            &space_a,
            &CliWriteInboxRequest {
                entry_type: "note".to_owned(),
                title: "Blocked".to_owned(),
                body: "Read-only token cannot write.\n".to_owned(),
                attribution: None,
                sources: Vec::new(),
                target_path: None,
                stale_after: None,
                due: None,
                assignee: None,
                extra: BTreeMap::new(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(write_with_readonly.http_status(), Some(403));

    // Revoking `tok-revocable-a` immediately blocks further REST calls with HTTP 401.
    let revocable_client = MnemosyneRestClient::new(&server.base_url, TOKEN_REVOKABLE_A).unwrap();
    assert!(
        revocable_client
            .read_entry(&space_a, "index.md")
            .await
            .is_ok()
    );
    assert!(
        server
            .service
            .policy()
            .revoke_token("tok-revocable-a")
            .await
            .unwrap()
    );
    let after_revoke = revocable_client
        .read_entry(&space_a, "index.md")
        .await
        .unwrap_err();
    assert_eq!(after_revoke.http_status(), Some(401));
}

#[tokio::test]
async fn rest_inbox_review_promotion_disposable_index_and_audit_log_end_to_end() {
    let server = start_test_server().await;
    let space_a = SpaceId::new("space-a").unwrap();

    let owner_client = MnemosyneRestClient::new(&server.base_url, TOKEN_ALICE_SPACE_A).unwrap();
    let agent_client = MnemosyneRestClient::new(&server.base_url, TOKEN_AGENT_SPACE_A).unwrap();

    // Progressive disclosure: reading root `index.md` works cleanly.
    let root_index = agent_client.read_entry(&space_a, "index.md").await.unwrap();
    assert_eq!(root_index.entry_type, "index");
    assert!(root_index.body.contains("Knowledge space"));

    // Agent proposes two claims to inbox: a commitment and a questionable preference.
    let proposed_commitment = agent_client
        .write_inbox(
            &space_a,
            &CliWriteInboxRequest {
                entry_type: "commitment".to_owned(),
                title: "Deliver M2 benchmark summary".to_owned(),
                body: "Share latency numbers with [[people/sam|Sam]].\n".to_owned(),
                attribution: None, // Agent principal defaults to `ai-inferred`
                sources: vec!["chat:session-77#msg-4".to_owned()],
                target_path: Some("commitments/m2-benchmark.md".to_owned()),
                stale_after: NaiveDate::from_ymd_opt(2027, 2, 1),
                due: NaiveDate::from_ymd_opt(2027, 1, 5),
                assignee: None,
                extra: BTreeMap::from([("x-priority".to_owned(), json!("high"))]),
            },
        )
        .await
        .unwrap();
    assert_eq!(proposed_commitment.outcome, CliProposalOutcome::Proposed);
    assert_eq!(
        proposed_commitment.attribution,
        ClaimAttribution::AiInferred
    );
    assert_eq!(
        proposed_commitment.inbox_path.as_deref(),
        Some("inbox/m2-benchmark.md")
    );

    let proposed_noise = agent_client
        .write_inbox(
            &space_a,
            &CliWriteInboxRequest {
                entry_type: "preference".to_owned(),
                title: "Prefers Comic Sans everywhere".to_owned(),
                body: "Hallucinated font preference.\n".to_owned(),
                attribution: None,
                sources: Vec::new(),
                target_path: None,
                stale_after: None,
                due: None,
                assignee: None,
                extra: BTreeMap::new(),
            },
        )
        .await
        .unwrap();

    // Unreviewed inbox items do NOT pollute active search or active commitments list.
    let before_review_search = owner_client
        .search(&CliSearchRequest {
            query: "benchmark latency Comic Sans".to_owned(),
            spaces: vec![space_a.clone()],
            entry_types: Vec::new(),
            include_inbox: false,
            include_archived: false,
            as_of_date: None,
            limit: None,
            offset: None,
        })
        .await
        .unwrap();
    assert!(before_review_search.hits.is_empty());

    // AgentOnly role CANNOT list or review the inbox!
    assert_eq!(
        agent_client
            .list_inbox(&space_a, CliPage::default())
            .await
            .unwrap_err()
            .http_status(),
        Some(403)
    );
    assert_eq!(
        agent_client
            .review_inbox(
                &space_a,
                &CliReviewInboxRequest {
                    inbox_path: proposed_commitment.inbox_path.clone().unwrap(),
                    decision: CliReviewDecision::Accept,
                    destination_path: None,
                    title: None,
                    body: None,
                    entry_type: None,
                    stale_after: None,
                    merge_into: None,
                },
            )
            .await
            .unwrap_err()
            .http_status(),
        Some(403)
    );

    // Owner lists inbox, accepts the commitment (with an edited title), and rejects the noise.
    let inbox_listing = owner_client
        .list_inbox(&space_a, CliPage::default())
        .await
        .unwrap();
    assert_eq!(inbox_listing.items.len(), 2);

    let accepted = owner_client
        .review_inbox(
            &space_a,
            &CliReviewInboxRequest {
                inbox_path: proposed_commitment.inbox_path.unwrap(),
                decision: CliReviewDecision::Accept,
                destination_path: None,
                title: Some("Deliver verified M2 benchmark summary".to_owned()),
                body: None,
                entry_type: None,
                stale_after: None,
                merge_into: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(accepted.final_path, "commitments/m2-benchmark.md");
    assert_eq!(accepted.status, "active");
    assert_eq!(accepted.reviewed_by, "alice");

    let rejected = owner_client
        .review_inbox(
            &space_a,
            &CliReviewInboxRequest {
                inbox_path: proposed_noise.inbox_path.unwrap(),
                decision: CliReviewDecision::Reject,
                destination_path: None,
                title: None,
                body: None,
                entry_type: None,
                stale_after: None,
                merge_into: None,
            },
        )
        .await
        .unwrap();
    assert!(rejected.final_path.starts_with("archive/inbox/"));
    assert_eq!(rejected.status, "archived");

    assert!(
        owner_client
            .list_inbox(&space_a, CliPage::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );

    // Promoted commitment is now active, searchable, ordered first by due date,
    // preserves custom OKF keys (`x-priority`), and links into `people/sam.md`!
    let active_entry = owner_client
        .read_entry(&space_a, "commitments/m2-benchmark.md")
        .await
        .unwrap();
    assert_eq!(
        active_entry.title.as_deref(),
        Some("Deliver verified M2 benchmark summary")
    );
    assert_eq!(active_entry.extra.get("x-priority"), Some(&json!("high")));

    let sam_entry = owner_client
        .read_entry(&space_a, "people/sam.md")
        .await
        .unwrap();
    assert!(
        sam_entry
            .backlinks
            .contains(&"space-a/commitments/m2-benchmark.md".to_owned())
    );

    let commitments = owner_client
        .list_commitments(&[], CliCommitmentsFilter::default())
        .await
        .unwrap();
    assert_eq!(commitments.commitments.len(), 2);
    // Due 2027-01-05 sorts ahead of existing 2027-01-10.
    assert_eq!(
        commitments.commitments[0].path,
        "commitments/m2-benchmark.md"
    );

    // Verify audit log lives in Turso (never in the space git repo) and captured events.
    let audit_events = server
        .service
        .policy()
        .query_audit_log(&AuditQuery::default())
        .await
        .unwrap();
    assert!(
        audit_events
            .iter()
            .any(|event| event.outcome == AuditOutcome::Allowed
                && event.operation == Operation::ReviewInbox)
    );
    assert!(
        audit_events
            .iter()
            .any(|event| event.outcome == AuditOutcome::Denied
                && event.operation == Operation::ReviewInbox)
    );
    let space_a_repo = server.service.space_repository(&space_a).unwrap();
    assert!(!space_a_repo.root().join("policy.turso").exists());

    // Delete `index.turso` completely and restart `MnemosyneService::from_config`:
    // index rebuilds automatically from git while policy/audit DB stays intact!
    let search_before_wipe = owner_client
        .search(&CliSearchRequest {
            query: "benchmark latency".to_owned(),
            spaces: vec![space_a.clone()],
            entry_types: Vec::new(),
            include_inbox: false,
            include_archived: false,
            as_of_date: None,
            limit: None,
            offset: None,
        })
        .await
        .unwrap();
    assert_eq!(search_before_wipe.hits.len(), 1);

    drop(server.service);
    fs::remove_file(&server.config.index_db_path).unwrap();
    let restarted_service = MnemosyneService::from_config(&server.config).await.unwrap();
    let rebuilt_search = restarted_service
        .search(
            Some(TOKEN_ALICE_SPACE_A),
            mnemosyne_server::api_types::SearchRequest {
                query: "benchmark latency".to_owned(),
                spaces: vec![space_a],
                entry_types: Vec::new(),
                include_inbox: false,
                include_archived: false,
                as_of_date: None,
                limit: None,
                offset: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(rebuilt_search.hits.len(), 1);
    assert_eq!(rebuilt_search.hits[0].path, "commitments/m2-benchmark.md");
}

async fn mcp_rpc(
    http: &Client,
    base_url: &str,
    token: &str,
    id: i64,
    method: &str,
    params: Value,
) -> Value {
    let response = http
        .post(format!("{base_url}/mcp"))
        .bearer_auth(token)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    response.json::<Value>().await.unwrap()
}

#[tokio::test]
async fn mcp_over_http_exposes_all_tools_and_enforces_cross_space_isolation() {
    let server = start_test_server().await;
    let http = Client::new();

    // Unauthenticated MCP calls are rejected at the HTTP layer with 401.
    let unauth = http
        .post(format!("{}/mcp", server.base_url))
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status().as_u16(), 401);

    // 1. Handshake: `initialize` -> `notifications/initialized` (202) -> `tools/list`.
    let init_reply = mcp_rpc(
        &http,
        &server.base_url,
        TOKEN_ALICE_SPACE_A,
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "test-mcp-client", "version": "1.0.0" }
        }),
    )
    .await;
    assert_eq!(init_reply["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(
        init_reply["result"]["serverInfo"]["name"],
        "mnemosyne-server"
    );

    let notif_res = http
        .post(format!("{}/mcp", server.base_url))
        .bearer_auth(TOKEN_ALICE_SPACE_A)
        .json(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(notif_res.status().as_u16(), 202);

    let tools_reply = mcp_rpc(
        &http,
        &server.base_url,
        TOKEN_ALICE_SPACE_A,
        2,
        "tools/list",
        json!({}),
    )
    .await;
    let tool_names: BTreeSet<String> = tools_reply["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        tool_names,
        BTreeSet::from([
            "search".to_owned(),
            "read".to_owned(),
            "remember".to_owned(),
            "ingest".to_owned(),
            "list_commitments".to_owned(),
            "complete_commitment".to_owned(),
            "review_inbox".to_owned(),
            "graph".to_owned(),
            "ingest_jobs".to_owned(),
            "ingest_job".to_owned(),
            "cancel_ingest_job".to_owned(),
            "set_reminder".to_owned(),
            "upcoming_reminders".to_owned(),
            "cancel_reminder".to_owned(),
            "snooze_reminder".to_owned(),
            "reminder_done".to_owned(),
            "whoami".to_owned(),
            "reminder_settings".to_owned(),
            "list_reminders".to_owned(),
            "link_chat".to_owned(),
            "admin_overview".to_owned(),
            "administer".to_owned(),
            "provider_models".to_owned(),
            "admin_history".to_owned(),
            "audit_log".to_owned(),
        ])
    );

    // 2. Call all 5 MCP tools end-to-end against `space-a`.
    // 2a. `remember` (called by agent token on space-a)
    let remember_reply = mcp_rpc(
        &http,
        &server.base_url,
        TOKEN_AGENT_SPACE_A,
        3,
        "tools/call",
        json!({
            "name": "remember",
            "arguments": {
                "space": "space-a",
                "entry_type": "commitment",
                "title": "Prepare NixOS module draft",
                "body": "Follow up with [[people/sam]] on Caddy loopback port.\n",
                "sources": ["mcp:claude-code/turn-12"],
                "due": "2027-01-08"
            }
        }),
    )
    .await;
    assert!(remember_reply.get("error").is_none());
    let inbox_path = remember_reply["result"]["structuredContent"]["inbox_path"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        remember_reply["result"]["structuredContent"]["attribution"],
        "ai-inferred"
    );

    // 2b. `review_inbox` (`list`, then `accept` by owner token on space-a)
    let list_inbox_reply = mcp_rpc(
        &http,
        &server.base_url,
        TOKEN_ALICE_SPACE_A,
        4,
        "tools/call",
        json!({
            "name": "review_inbox",
            "arguments": {
                "space": "space-a",
                "action": "list"
            }
        }),
    )
    .await;
    assert_eq!(
        list_inbox_reply["result"]["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let accept_reply = mcp_rpc(
        &http,
        &server.base_url,
        TOKEN_ALICE_SPACE_A,
        5,
        "tools/call",
        json!({
            "name": "review_inbox",
            "arguments": {
                "space": "space-a",
                "action": "accept",
                "inbox_path": inbox_path
            }
        }),
    )
    .await;
    let promoted_path = accept_reply["result"]["structuredContent"]["final_path"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        accept_reply["result"]["structuredContent"]["status"],
        "active"
    );

    // 2c. `search`
    let search_reply = mcp_rpc(
        &http,
        &server.base_url,
        TOKEN_AGENT_SPACE_A,
        6,
        "tools/call",
        json!({
            "name": "search",
            "arguments": {
                "query": "Caddy loopback NixOS"
            }
        }),
    )
    .await;
    let hits = search_reply["result"]["structuredContent"]["hits"]
        .as_array()
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["path"], promoted_path);

    // 2d. `read`
    let read_reply = mcp_rpc(
        &http,
        &server.base_url,
        TOKEN_AGENT_SPACE_A,
        7,
        "tools/call",
        json!({
            "name": "read",
            "arguments": {
                "space": "space-a",
                "path": promoted_path
            }
        }),
    )
    .await;
    assert_eq!(
        read_reply["result"]["structuredContent"]["outgoing_links"],
        json!(["space-a/people/sam"])
    );

    // 2e. `list_commitments`
    let commitments_reply = mcp_rpc(
        &http,
        &server.base_url,
        TOKEN_AGENT_SPACE_A,
        8,
        "tools/call",
        json!({
            "name": "list_commitments",
            "arguments": {}
        }),
    )
    .await;
    assert_eq!(
        commitments_reply["result"]["structuredContent"]["commitments"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // 3. Negative cross-space tests for EVERY MCP tool using `space-a` token against `space-b`!
    let forbidden_calls = [
        (
            "search",
            json!({ "query": "Zephyr", "spaces": ["space-b"] }),
        ),
        (
            "read",
            json!({ "space": "space-b", "path": "secrets/roadmap.md" }),
        ),
        (
            "remember",
            json!({
                "space": "space-b",
                "entry_type": "note",
                "title": "Intrusion",
                "body": "Must be blocked"
            }),
        ),
        (
            "ingest",
            json!({
                "space": "space-b",
                "content": "Must be blocked before anything is archived",
                "source_reference": "intrusion"
            }),
        ),
        ("list_commitments", json!({ "space": "space-b" })),
        (
            "complete_commitment",
            json!({ "space": "space-b", "path": "commitments/x.md" }),
        ),
        (
            "review_inbox",
            json!({ "space": "space-b", "action": "list" }),
        ),
        (
            "review_inbox",
            json!({ "space": "space-b", "action": "merge", "inbox_path": "inbox/x.md", "merge_into": "notes/y.md" }),
        ),
    ];

    for (idx, (tool_name, arguments)) in forbidden_calls.into_iter().enumerate() {
        let reply = mcp_rpc(
            &http,
            &server.base_url,
            TOKEN_ALICE_SPACE_A,
            100 + idx as i64,
            "tools/call",
            json!({
                "name": tool_name,
                "arguments": arguments
            }),
        )
        .await;
        assert!(
            reply.get("result").is_none(),
            "MCP tool `{tool_name}` leaked a result across space boundary: {reply}"
        );
        assert_eq!(
            reply["error"]["code"], -32003,
            "MCP tool `{tool_name}` must fail with -32003 (forbidden), got: {reply}"
        );
    }
}
