//! M4 over HTTP: completing commitments, per-user reminder settings, and the
//! scheduler planning, recording and delivering reminders only to users who
//! can still read the space.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use chrono::{NaiveDate, TimeZone, Utc};
use mnemosyne_cli::{
    CliCommitmentsFilter, CliCompleteCommitmentRequest, CliError, CliNotificationPreferenceUpdate,
    CliPage, MnemosyneRestClient,
};
use mnemosyne_core::SpaceId;
use mnemosyne_llm::ModelRouter;
use mnemosyne_notify::{
    ChannelConfig, ChannelKind, DeliveryChannel, NotificationPreference, NotifyConfig,
    RecordingChannel,
};
use mnemosyne_okf::{Document, Frontmatter};
use mnemosyne_policy::{Operation, PrincipalKind, SpaceRole};
use mnemosyne_server::{
    MembershipConfig, MnemosyneService, PrincipalConfig, ServerConfig, SpaceConfig, TokenConfig,
    build_router,
};
use mnemosyne_store::{Committer, EntryPath, SpaceRepository};
use reqwest::Client;
use serde_json::{Value, json};
use serde_yaml_ng::Value as YamlValue;
use tokio::net::TcpListener;

const ALICE_TOKEN: &str = "mem_alice_reminders_secret_01";
const BOB_TOKEN: &str = "mem_bob_reminders_secret_0002";
const AGENT_TOKEN: &str = "mem_agent_reminders_secret_03";

struct TestServer {
    base_url: String,
    service: Arc<MnemosyneService>,
    journal: Arc<RecordingChannel>,
    phone: Arc<RecordingChannel>,
    _directory: tempfile::TempDir,
}

fn commitment(title: &str, status: &str, due: &str, assignee: Option<&str>) -> Document {
    let mut frontmatter = Frontmatter::new("commitment");
    frontmatter.title = Some(title.to_owned());
    frontmatter.status = Some(status.to_owned());
    frontmatter
        .extra
        .insert("due".to_owned(), YamlValue::String(due.to_owned()));
    if let Some(assignee) = assignee {
        frontmatter.extra.insert(
            "assignee".to_owned(),
            YamlValue::String(assignee.to_owned()),
        );
    }
    Document::new(frontmatter, format!("{title}.\n"))
}

fn seed_space(path: &Path, entries: &[(&str, Document)]) {
    let repository = SpaceRepository::init_or_open(path, Committer::default()).unwrap();
    for (entry_path, document) in entries {
        repository
            .write(&EntryPath::new(entry_path).unwrap(), document, "seed")
            .unwrap();
    }
}

async fn start() -> TestServer {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let private = SpaceId::new("private").unwrap();
    let team = SpaceId::new("team").unwrap();
    let private_path = root.join("spaces/private");
    let team_path = root.join("spaces/team");
    seed_space(
        &private_path,
        &[
            (
                "commitments/taxes.md",
                commitment("File taxes", "active", "2027-03-10", None),
            ),
            (
                "commitments/visa.md",
                commitment("Renew visa", "active", "2027-03-12", Some("Bob")),
            ),
            (
                "commitments/no-date.md",
                commitment("Someday", "active", "not a date", None),
            ),
            (
                "inbox/commitments/proposed.md",
                commitment("Proposed only", "inbox", "2027-03-10", None),
            ),
        ],
    );
    seed_space(
        &team_path,
        &[(
            "commitments/launch.md",
            commitment("Launch Atlas", "contested", "2027-03-10", None),
        )],
    );

    let token = |id: &str, principal: &str, raw: &str, operations| TokenConfig {
        id: id.to_owned(),
        principal: principal.to_owned(),
        description: None,
        token_hash: None,
        token_file: None,
        raw_token: Some(raw.to_owned()),
        spaces: BTreeSet::from([private.clone(), team.clone()]),
        operations,
    };
    let member = |space: &SpaceId, principal: &str, role| MembershipConfig {
        space: space.clone(),
        principal: principal.to_owned(),
        role,
    };
    let principal = |id: &str, display_name: &str, kind| PrincipalConfig {
        id: id.to_owned(),
        display_name: display_name.to_owned(),
        kind,
    };
    let config = ServerConfig {
        listen_addr: "127.0.0.1:0".parse().unwrap(),
        index_db_path: root.join("state/index.turso"),
        policy_db_path: root.join("state/policy.turso"),
        raw_archive_path: None,
        committer_name: "memory-test".to_owned(),
        committer_email: "memory-test@localhost".to_owned(),
        spaces: vec![
            SpaceConfig {
                id: private.clone(),
                path: private_path,
                sensitive: false,
                owner_names: Vec::new(),
            },
            SpaceConfig {
                id: team.clone(),
                path: team_path,
                sensitive: false,
                owner_names: Vec::new(),
            },
        ],
        principals: vec![
            principal("alice", "Alice", PrincipalKind::User),
            principal("bob", "Bob", PrincipalKind::User),
            principal("assistant", "Assistant", PrincipalKind::Agent),
        ],
        memberships: vec![
            member(&private, "alice", SpaceRole::owner()),
            member(&team, "alice", SpaceRole::owner()),
            member(&private, "bob", SpaceRole::reader()),
            member(&private, "assistant", SpaceRole::agent_only()),
        ],
        tokens: vec![
            token("tok-alice", "alice", ALICE_TOKEN, Operation::all()),
            token("tok-bob", "bob", BOB_TOKEN, Operation::all()),
            token(
                "tok-agent",
                "assistant",
                AGENT_TOKEN,
                Operation::editor_default(),
            ),
        ],
        llm: Default::default(),
        ingest: Default::default(),
        notify: NotifyConfig {
            db_path: Some(root.join("state/notify.turso")),
            channels: vec![ChannelConfig {
                name: "journal".to_owned(),
                kind: ChannelKind::Log,
                url: None,
                bearer_token_env: None,
                bearer_token_file: None,
                bearer_token: None,
                timeout_seconds: 5,
            }],
            preferences: vec![NotificationPreference {
                channels: ["journal"]
                    .into_iter()
                    .map(|name| mnemosyne_core::ChannelName::new(name).unwrap())
                    .collect(),
                ..NotificationPreference::new("alice")
            }],
            ..NotifyConfig::default()
        },
    };

    let journal = Arc::new(RecordingChannel::new("journal"));
    let phone = Arc::new(RecordingChannel::new("phone"));
    let channels: BTreeMap<String, Arc<dyn DeliveryChannel>> = BTreeMap::from([
        (
            "journal".to_owned(),
            journal.clone() as Arc<dyn DeliveryChannel>,
        ),
        (
            "phone".to_owned(),
            phone.clone() as Arc<dyn DeliveryChannel>,
        ),
    ]);
    let service = Arc::new(
        MnemosyneService::from_config_with_channels(&config, ModelRouter::default(), channels)
            .await
            .unwrap(),
    );
    assert_eq!(
        service.reminder_tick_period(),
        Some(std::time::Duration::from_secs(300))
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = build_router(service.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    TestServer {
        base_url: format!("http://{address}"),
        service,
        journal,
        phone,
        _directory: directory,
    }
}

fn status_of(error: CliError) -> u16 {
    match error {
        CliError::HttpStatus { status, .. } => status,
        other => panic!("expected an HTTP status, got {other}"),
    }
}

fn delivered_slots(channel: &RecordingChannel) -> Vec<(String, String)> {
    channel
        .delivered()
        .into_iter()
        .map(|event| (event.entry_path.unwrap_or_default(), event.slot))
        .collect()
}

#[tokio::test]
async fn preferences_ticks_completion_and_revocation() {
    let server = start().await;
    let alice = MnemosyneRestClient::new(&server.base_url, ALICE_TOKEN).unwrap();
    let bob = MnemosyneRestClient::new(&server.base_url, BOB_TOKEN).unwrap();
    let agent = MnemosyneRestClient::new(&server.base_url, AGENT_TOKEN).unwrap();
    let private = SpaceId::new("private").unwrap();
    let team = SpaceId::new("team").unwrap();

    // Settings: config seeds Alice; Bob starts from switched-off defaults.
    let alice_view = alice.notification_preferences().await.unwrap();
    assert_eq!(alice_view.source, "config");
    assert_eq!(alice_view.preference.lead_days, [1]);
    assert_eq!(alice_view.available_channels, ["journal", "phone"]);
    let bob_view = bob.notification_preferences().await.unwrap();
    assert_eq!(bob_view.source, "default");
    assert!(!bob_view.preference.enabled);

    let bob_view = bob
        .update_notification_preferences(&CliNotificationPreferenceUpdate {
            channels: Some(vec!["phone".to_owned()]),
            lead_days: Some(vec![2]),
            deliver_at: Some("08:00".to_owned()),
            timezone: Some("Asia/Yerevan".to_owned()),
            ..CliNotificationPreferenceUpdate::default()
        })
        .await
        .unwrap();
    assert_eq!(bob_view.source, "user");
    assert!(bob_view.preference.enabled, "saving settings opts in");
    assert_eq!(bob_view.preference.timezone, "Asia/Yerevan");

    for bad_update in [
        CliNotificationPreferenceUpdate {
            channels: Some(vec!["pager".to_owned()]),
            ..Default::default()
        },
        CliNotificationPreferenceUpdate {
            spaces: Some(vec![SpaceId::new("elsewhere").unwrap()]),
            ..Default::default()
        },
        CliNotificationPreferenceUpdate {
            deliver_at: Some("8 o'clock".to_owned()),
            ..Default::default()
        },
        CliNotificationPreferenceUpdate {
            timezone: Some("Mars/Olympus".to_owned()),
            ..Default::default()
        },
    ] {
        let error = bob
            .update_notification_preferences(&bad_update)
            .await
            .unwrap_err();
        let status = status_of(error);
        assert!(status == 400 || status == 422, "{bad_update:?} -> {status}");
    }
    assert_eq!(
        status_of(agent.notification_preferences().await.unwrap_err()),
        403,
        "agents have no reminder settings"
    );

    // Tick on Mar 9, 10:00 UTC.
    let first_tick = Utc.with_ymd_and_hms(2027, 3, 9, 10, 0, 0).unwrap();
    let report = server.service.run_reminder_tick(first_tick).await.unwrap();
    assert_eq!(report.new_reminders, 3);
    assert_eq!(report.delivery.delivered, 3);
    let mut alice_slots = delivered_slots(&server.journal);
    alice_slots.sort();
    assert_eq!(
        alice_slots,
        [
            ("commitments/launch.md".to_owned(), "before-1".to_owned()),
            ("commitments/taxes.md".to_owned(), "before-1".to_owned()),
        ],
        "Alice: not the inbox proposal, not Bob's visa, not the undated one"
    );
    assert_eq!(
        delivered_slots(&server.phone),
        [("commitments/taxes.md".to_owned(), "before-2".to_owned())],
        "Bob: lead 2 days, and no team space"
    );

    let again = server.service.run_reminder_tick(first_tick).await.unwrap();
    assert_eq!(again.new_reminders, 0);
    assert_eq!(again.delivery.delivered, 0);

    // Completing: owners may, readers and agents may not.
    let done = alice
        .complete_commitment(
            &private,
            &CliCompleteCommitmentRequest {
                path: "commitments/taxes.md".to_owned(),
                completed_on: Some(NaiveDate::from_ymd_opt(2027, 3, 9).unwrap()),
                reopen: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(done.completed, NaiveDate::from_ymd_opt(2027, 3, 9));
    assert_eq!(done.updated_by, "alice");
    let complete_visa = CliCompleteCommitmentRequest {
        path: "commitments/visa.md".to_owned(),
        completed_on: None,
        reopen: false,
    };
    assert_eq!(
        status_of(
            bob.complete_commitment(&private, &complete_visa)
                .await
                .unwrap_err()
        ),
        403
    );
    assert_eq!(
        status_of(
            agent
                .complete_commitment(&private, &complete_visa)
                .await
                .unwrap_err()
        ),
        403
    );
    assert_eq!(
        status_of(
            bob.complete_commitment(
                &team,
                &CliCompleteCommitmentRequest {
                    path: "commitments/launch.md".to_owned(),
                    completed_on: None,
                    reopen: false,
                },
            )
            .await
            .unwrap_err()
        ),
        403
    );
    for (path, expected_status) in [
        ("inbox/commitments/proposed.md", 409),
        ("commitments/missing.md", 404),
    ] {
        let error = alice
            .complete_commitment(
                &private,
                &CliCompleteCommitmentRequest {
                    path: path.to_owned(),
                    completed_on: None,
                    reopen: false,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(status_of(error), expected_status, "{path}");
    }

    let open = alice
        .list_commitments(
            std::slice::from_ref(&private),
            CliCommitmentsFilter::default(),
        )
        .await
        .unwrap();
    let open_paths: Vec<_> = open
        .commitments
        .iter()
        .map(|item| item.path.as_str())
        .collect();
    assert_eq!(
        open_paths,
        ["commitments/visa.md", "commitments/no-date.md"]
    );
    assert_eq!(open.commitments[0].assignee.as_deref(), Some("Bob"));
    let with_done = alice
        .list_commitments(
            std::slice::from_ref(&private),
            CliCommitmentsFilter {
                include_completed: true,
                ..CliCommitmentsFilter::default()
            },
        )
        .await
        .unwrap();
    let taxes = with_done
        .commitments
        .iter()
        .find(|item| item.path == "commitments/taxes.md")
        .unwrap();
    assert_eq!(taxes.completed, NaiveDate::from_ymd_opt(2027, 3, 9));

    // Mar 10, 10:00 UTC: taxes is done; the team launch is due today; Bob's
    // visa reaches its 2-day lead (08:00 in Yerevan is 04:00 UTC).
    let second_tick = Utc.with_ymd_and_hms(2027, 3, 10, 10, 0, 0).unwrap();
    let report = server.service.run_reminder_tick(second_tick).await.unwrap();
    assert_eq!(report.new_reminders, 2);
    assert_eq!(
        delivered_slots(&server.journal).last().unwrap(),
        &("commitments/launch.md".to_owned(), "due".to_owned())
    );
    let bob_last = server.phone.delivered().pop().unwrap();
    assert_eq!(bob_last.entry_path.as_deref(), Some("commitments/visa.md"));
    assert_eq!(bob_last.slot, "before-2");

    // The reminder feed, newest first, with delivery outcomes.
    let alice_feed = alice.list_reminders(CliPage::default()).await.unwrap();
    assert_eq!(alice_feed.reminders.len(), 3);
    assert_eq!(alice_feed.reminders[0].kind, "due_today");
    assert_eq!(alice_feed.reminders[0].deliveries[0].state, "delivered");
    assert_eq!(
        bob.list_reminders(CliPage {
            limit: Some(1),
            offset: None
        })
        .await
        .unwrap()
        .reminders
        .len(),
        1
    );

    // Losing access hides old reminders and stops new ones.
    server
        .service
        .policy()
        .remove_membership(&private, "bob")
        .await
        .unwrap();
    assert!(
        bob.list_reminders(CliPage::default())
            .await
            .unwrap()
            .reminders
            .is_empty()
    );
    let third_tick = Utc.with_ymd_and_hms(2027, 3, 11, 10, 0, 0).unwrap();
    let phone_before = server.phone.delivered().len();
    server.service.run_reminder_tick(third_tick).await.unwrap();
    assert_eq!(server.phone.delivered().len(), phone_before);

    // Reopening brings it back.
    let reopened = alice
        .complete_commitment(
            &private,
            &CliCompleteCommitmentRequest {
                path: "commitments/taxes.md".to_owned(),
                completed_on: None,
                reopen: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(reopened.completed, None);
    let open_again = alice
        .list_commitments(
            std::slice::from_ref(&private),
            CliCommitmentsFilter::default(),
        )
        .await
        .unwrap();
    assert!(
        open_again
            .commitments
            .iter()
            .any(|item| item.path == "commitments/taxes.md")
    );
}

#[tokio::test]
async fn mcp_complete_commitment_and_unconfigured_reminders() {
    let server = start().await;
    let http = Client::new();
    let reply: Value = http
        .post(format!("{}/mcp", server.base_url))
        .bearer_auth(ALICE_TOKEN)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "complete_commitment",
                "arguments": {
                    "space": "private",
                    "path": "commitments/visa.md",
                    "completed_on": "2027-03-11"
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let result = &reply["result"]["structuredContent"];
    assert_eq!(result["completed"], "2027-03-11", "{reply}");

    let listed: Value = http
        .post(format!("{}/mcp", server.base_url))
        .bearer_auth(ALICE_TOKEN)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "list_commitments",
                "arguments": { "space": "private", "include_completed": true }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let commitments = listed["result"]["structuredContent"]["commitments"]
        .as_array()
        .unwrap();
    let visa = commitments
        .iter()
        .find(|item| item["path"] == "commitments/visa.md")
        .unwrap();
    assert_eq!(visa["completed"], "2027-03-11");

    // A server without `[notify] db_path` answers 503 and has no scheduler.
    let directory = tempfile::tempdir().unwrap();
    let bare = ServerConfig::parse_toml(&format!(
        "index_db_path = {index:?}\npolicy_db_path = {policy:?}\n",
        index = directory.path().join("index.turso"),
        policy = directory.path().join("policy.turso"),
    ))
    .unwrap();
    let bare_service = MnemosyneService::from_config_with_models(&bare, ModelRouter::default())
        .await
        .unwrap();
    assert!(bare_service.reminder_tick_period().is_none());
    assert!(bare_service.run_reminder_tick(Utc::now()).await.is_err());
}

#[tokio::test]
async fn session_lists_member_spaces_with_allowed_operations() {
    let server = start().await;
    let session = |token: &str| {
        let client = MnemosyneRestClient::new(&server.base_url, token).unwrap();
        async move { client.session().await }
    };

    let alice = session(ALICE_TOKEN).await.unwrap();
    assert_eq!(alice.principal.principal_id, "alice");
    assert_eq!(alice.principal.kind, "user");
    assert_eq!(alice.token_id, "tok-alice");
    let alice_spaces: Vec<_> = alice
        .spaces
        .iter()
        .map(|space| (space.space_id.as_str(), space.role.as_str()))
        .collect();
    assert_eq!(alice_spaces, [("private", "owner"), ("team", "owner")]);
    assert!(
        alice.spaces[0]
            .operations
            .contains(&"review_inbox".to_owned())
    );
    assert_eq!(alice.personal_operations, ["manage_notifications"]);
    assert!(alice.reminders_available);

    // Bob's token names both spaces, but he is only a reader of one.
    let bob = session(BOB_TOKEN).await.unwrap();
    assert_eq!(bob.spaces.len(), 1);
    assert_eq!(bob.spaces[0].role, "reader");
    let bob_operations = &bob.spaces[0].operations;
    assert!(bob_operations.contains(&"search".to_owned()));
    assert!(!bob_operations.contains(&"write_inbox".to_owned()));
    assert!(!bob_operations.contains(&"review_inbox".to_owned()));

    let agent = session(AGENT_TOKEN).await.unwrap();
    assert_eq!(agent.principal.kind, "agent");
    assert!(agent.personal_operations.is_empty());
    assert_eq!(agent.spaces[0].role, "agent-only");
    assert!(
        agent.spaces[0]
            .operations
            .contains(&"write_inbox".to_owned())
    );
    assert!(
        !agent.spaces[0]
            .operations
            .contains(&"review_inbox".to_owned())
    );

    let unknown = session("mem_not_a_configured_token").await.unwrap_err();
    assert_eq!(status_of(unknown), 401);
}

async fn mcp_tool(server: &TestServer, token: &str, name: &str, arguments: Value) -> Value {
    Client::new()
        .post(format!("{}/mcp", server.base_url))
        .bearer_auth(token)
        .json(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

/// The tool result's JSON payload (MCP wraps it as text content).
fn tool_payload(reply: &Value) -> Value {
    let text = reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("no tool result: {reply}"));
    serde_json::from_str(text).unwrap()
}

#[tokio::test]
async fn mcp_offers_whoami_reminder_settings_and_the_reminder_feed() {
    let server = start().await;

    let session = tool_payload(&mcp_tool(&server, ALICE_TOKEN, "whoami", json!({})).await);
    assert_eq!(session["principal"]["principal_id"], "alice");
    assert_eq!(session["spaces"].as_array().unwrap().len(), 2);

    // No arguments reads; any field changes.
    let settings =
        tool_payload(&mcp_tool(&server, BOB_TOKEN, "reminder_settings", json!({})).await);
    assert_eq!(settings["source"], "default");
    let settings = tool_payload(
        &mcp_tool(
            &server,
            BOB_TOKEN,
            "reminder_settings",
            json!({ "channels": ["phone"], "lead_days": [3], "deliver_at": "08:00", "timezone": "Asia/Yerevan" }),
        )
        .await,
    );
    assert_eq!(settings["source"], "user");
    assert_eq!(settings["preference"]["lead_days"], json!([3]));
    assert_eq!(settings["preference"]["timezone"], "Asia/Yerevan");
    let refused = mcp_tool(
        &server,
        BOB_TOKEN,
        "reminder_settings",
        json!({ "colour": "red" }),
    )
    .await;
    assert!(refused["error"].is_object(), "{refused}");

    server
        .service
        .run_reminder_tick(Utc.with_ymd_and_hms(2027, 3, 9, 10, 0, 0).unwrap())
        .await
        .unwrap();
    let feed = tool_payload(
        &mcp_tool(
            &server,
            ALICE_TOKEN,
            "list_reminders",
            json!({ "limit": 5 }),
        )
        .await,
    );
    assert!(!feed["reminders"].as_array().unwrap().is_empty(), "{feed}");

    // Personal tools are for users, as over REST.
    let agent = mcp_tool(&server, AGENT_TOKEN, "reminder_settings", json!({})).await;
    assert_eq!(agent["error"]["code"], -32003, "{agent}");
    let agent_session = tool_payload(&mcp_tool(&server, AGENT_TOKEN, "whoami", json!({})).await);
    assert_eq!(agent_session["principal"]["kind"], "agent");
}
