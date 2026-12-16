//! M3 over HTTP: ingest → inbox with quotes → dedupe → conflict marking →
//! review (accept into `contested`, merge, edit), with scripted models.

use std::collections::BTreeSet;
use std::sync::Arc;

use mnemosyne_cli::{
    CliIngestRequest, CliMergeDraftRequest, CliPage, CliProposalOutcome, CliReviewDecision,
    CliReviewInboxRequest, CliSourceFormat, CliWriteInboxRequest, MnemosyneRestClient,
};
use mnemosyne_core::SpaceId;
use mnemosyne_ingest::IngestSettings;
use mnemosyne_llm::{
    HashingEmbedder, LlmTask, ModelRouter, ScriptedChatModel, ScriptedReaderAndJudge,
};
use mnemosyne_okf::{Document, Frontmatter};
use mnemosyne_policy::{Operation, PrincipalKind, SpaceRole};
use mnemosyne_server::{
    MembershipConfig, MnemosyneService, PrincipalConfig, ServerConfig, SpaceConfig, TokenConfig,
    build_router,
};
use mnemosyne_store::{Committer, EntryPath, SpaceRepository};
use serde_json::{Value, json};
use tokio::net::TcpListener;

const OWNER_TOKEN: &str = "mem_owner_private_secret_0001";
const AGENT_TOKEN: &str = "mem_agent_private_secret_0002";

struct TestServer {
    base_url: String,
    service: Arc<MnemosyneService>,
    extractor: Arc<ScriptedChatModel>,
    judge: Arc<ScriptedChatModel>,
    _directory: tempfile::TempDir,
}

fn active(entry_type: &str, title: &str, body: &str) -> Document {
    let mut frontmatter = Frontmatter::new(entry_type);
    frontmatter.title = Some(title.to_owned());
    frontmatter.status = Some("active".to_owned());
    frontmatter.sources = vec!["seed:fixture".to_owned()];
    Document::new(frontmatter, body)
}

async fn start() -> TestServer {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let private = SpaceId::new("private").unwrap();
    let health = SpaceId::new("health").unwrap();
    let private_path = root.join("spaces/private");
    {
        let repository =
            SpaceRepository::init_or_open(&private_path, Committer::default()).unwrap();
        for (path, document) in [
            (
                "decisions/standup-day.md",
                active(
                    "decision",
                    "Team standup day",
                    "The team standup happens every Monday at 10:00.\n",
                ),
            ),
            (
                "projects/atlas.md",
                active(
                    "project",
                    "Atlas launch",
                    "Atlas launches in March with the billing module.\n",
                ),
            ),
        ] {
            repository
                .write(&EntryPath::new(path).unwrap(), &document, "seed")
                .unwrap();
        }
    }

    let token = |id: &str, principal: &str, raw: &str, operations| TokenConfig {
        id: id.to_owned(),
        principal: principal.to_owned(),
        description: None,
        token_hash: None,
        token_file: None,
        raw_token: Some(raw.to_owned()),
        spaces: BTreeSet::from([private.clone(), health.clone()]),
        operations,
    };
    let config = ServerConfig {
        listen_addr: "127.0.0.1:0".parse().unwrap(),
        index_db_path: root.join("state/index.turso"),
        policy_db_path: root.join("state/policy.turso"),
        raw_archive_path: Some(root.join("state/raw")),
        committer_name: "memory-test".to_owned(),
        committer_email: "memory-test@localhost".to_owned(),
        spaces: vec![
            SpaceConfig {
                id: private.clone(),
                path: private_path,
                private: false,
                owner_names: vec!["Khachatur".to_owned()],
            },
            SpaceConfig {
                id: health.clone(),
                path: root.join("spaces/health"),
                private: true,
                owner_names: Vec::new(),
            },
        ],
        principals: vec![
            PrincipalConfig {
                id: "khachatur".to_owned(),
                display_name: "Khachatur".to_owned(),
                kind: PrincipalKind::User,
            },
            PrincipalConfig {
                id: "assistant".to_owned(),
                display_name: "Assistant".to_owned(),
                kind: PrincipalKind::Agent,
            },
        ],
        memberships: [&private, &health]
            .into_iter()
            .flat_map(|space| {
                [
                    MembershipConfig {
                        space: space.clone(),
                        principal: "khachatur".to_owned(),
                        role: SpaceRole::owner(),
                    },
                    MembershipConfig {
                        space: space.clone(),
                        principal: "assistant".to_owned(),
                        role: SpaceRole::agent_only(),
                    },
                ]
            })
            .collect(),
        tokens: vec![
            token("tok-owner", "khachatur", OWNER_TOKEN, Operation::all()),
            token(
                "tok-agent",
                "assistant",
                AGENT_TOKEN,
                Operation::editor_default(),
            ),
        ],
        notify: Default::default(),
        llm: Default::default(),
        ingest: IngestSettings {
            duplicate_similarity: mnemosyne_core::Fraction::new(0.97).unwrap(),
            related_similarity: mnemosyne_core::Fraction::new(0.3).unwrap(),
            ..IngestSettings::default()
        },
    };

    let extractor = Arc::new(ScriptedChatModel::new("scripted", []));
    let judge = Arc::new(ScriptedChatModel::new("judge", []));
    let router = ModelRouter::default()
        .with_chat_model(
            LlmTask::Chat,
            Arc::new(ScriptedReaderAndJudge::new(
                extractor.clone(),
                judge.clone(),
            )),
        )
        .with_embedder(Arc::new(HashingEmbedder::new(512)));
    let service = Arc::new(
        MnemosyneService::from_config_with_models(&config, router)
            .await
            .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = build_router(service.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    TestServer {
        base_url: format!("http://{address}"),
        service,
        extractor,
        judge,
        _directory: directory,
    }
}

fn review(inbox_path: &str, decision: CliReviewDecision) -> CliReviewInboxRequest {
    CliReviewInboxRequest {
        inbox_path: inbox_path.to_owned(),
        decision,
        destination_path: None,
        title: None,
        body: None,
        entry_type: None,
        stale_after: None,
        merge_into: None,
    }
}

fn remember(entry_type: &str, title: &str, body: &str) -> CliWriteInboxRequest {
    CliWriteInboxRequest {
        entry_type: entry_type.to_owned(),
        title: title.to_owned(),
        body: body.to_owned(),
        attribution: None,
        sources: vec!["chat:session-9".to_owned()],
        target_path: None,
        stale_after: None,
        due: None,
        assignee: None,
        extra: Default::default(),
    }
}

const NOTES: &str = "Call with Aram, 14 Dec.\n\nAram: I'll send the pitch deck by Friday.\nKhachatur: I prefer the demo on the ephen VPS.\n";

#[tokio::test]
async fn ingest_extracts_quoted_proposals_once() {
    let server = start().await;
    let private = SpaceId::new("private").unwrap();
    let agent = MnemosyneRestClient::new(&server.base_url, AGENT_TOKEN).unwrap();
    server.extractor.push_answer(
        json!({ "items": [
            {
                "entry_type": "commitment",
                "title": "Aram sends the pitch deck",
                "body": "Aram will send the pitch deck by Friday.",
                "attribution": "stated-by-other",
                "speaker": "Aram",
                "quotes": ["I'll send the pitch deck by Friday."],
                "due": "2026-12-18",
                "stale_after": null,
                "confidence": 0.9
            },
            {
                "entry_type": "preference",
                "title": "Demo on the ephen VPS",
                "body": "Khachatur prefers hosting the demo on the ephen VPS.",
                "attribution": "stated-by-other",
                "speaker": "Khachatur",
                "quotes": ["I prefer the demo on the ephen VPS."],
                "due": null,
                "stale_after": null,
                "confidence": 0.85
            }
        ]})
        .to_string(),
    );

    let request = CliIngestRequest {
        source_kind: "notes".to_owned(),
        source_reference: "call-aram-2026-12-14.md".to_owned(),
        format: CliSourceFormat::Markdown,
        content: NOTES.to_owned(),
        captured_at: None,
        owner_names: Vec::new(),
        force: false,
    };
    // An agent-only principal may ingest: it only writes to the inbox. The
    // source is queued at once and extracted by the worker.
    let job = agent.ingest(&private, &request).await.unwrap();
    assert_eq!(job.state, "queued");
    assert_eq!(job.parts_total, 1);
    assert!(job.report.is_none());
    assert_eq!(server.service.process_ingest_queue().await.unwrap(), 1);
    let job = agent.ingest_job(&job.job_id).await.unwrap();
    assert_eq!(job.state, "done", "{job:#?}");
    assert_eq!(job.parts_done, 1);
    let report = job.report.clone().unwrap();
    assert_eq!(report.proposed.len(), 2, "{report:#?}");
    assert!(report.rejected.is_empty());
    assert_eq!(report.commits.len(), 1);
    // The space's configured owner name corrects the model's attribution.
    assert_eq!(report.proposed[1].attribution.as_str(), "stated-by-owner");
    assert!(
        server.extractor.requests()[0]
            .user
            .contains("Owner: Khachatur")
    );

    let owner = MnemosyneRestClient::new(&server.base_url, OWNER_TOKEN).unwrap();
    // Jobs are their submitter's own.
    assert_eq!(
        owner
            .ingest_job(&job.job_id)
            .await
            .unwrap_err()
            .http_status(),
        Some(404)
    );
    assert_eq!(
        agent
            .ingest_jobs(None, CliPage::default())
            .await
            .unwrap()
            .jobs
            .len(),
        1
    );
    let inbox = owner
        .list_inbox(&private, CliPage::default())
        .await
        .unwrap();
    let deck = inbox
        .items
        .iter()
        .find(|item| item.path == "inbox/aram-sends-the-pitch-deck.md")
        .unwrap();
    assert_eq!(deck.quotes, ["I'll send the pitch deck by Friday."]);
    assert_eq!(deck.extracted_by.as_deref(), Some("scripted/scripted"));
    assert_eq!(
        deck.due.map(|date| date.to_string()).as_deref(),
        Some("2026-12-18")
    );
    assert!(
        deck.sources
            .contains(&"notes:call-aram-2026-12-14.md".to_owned())
    );
    assert!(
        deck.sources
            .iter()
            .any(|source| source == &format!("raw:{}", report.raw_content_id))
    );

    let again = agent.ingest(&private, &request).await.unwrap();
    server.service.process_ingest_queue().await.unwrap();
    let again = agent.ingest_job(&again.job_id).await.unwrap();
    assert!(again.report.unwrap().already_ingested);
    assert_eq!(server.extractor.requests().len(), 1);

    // A sensitive space has no `sensitive` route here: refused, not sent to
    // the general extraction model.
    let health = SpaceId::new("health").unwrap();
    let refused = owner.ingest(&health, &request).await.unwrap_err();
    assert_eq!(refused.http_status(), Some(503));
    assert_eq!(server.extractor.requests().len(), 1);

    // Secrets never reach the archive or the repository.
    let mut leaky = request.clone();
    leaky.content = "token ghp_abcdefghijklmnopqrstuvwxyz0123456789".to_owned();
    assert_eq!(
        owner
            .ingest(&private, &leaky)
            .await
            .unwrap_err()
            .http_status(),
        Some(400)
    );
}

#[tokio::test]
async fn duplicates_contradictions_merges_and_edits() {
    let server = start().await;
    let private = SpaceId::new("private").unwrap();
    let agent = MnemosyneRestClient::new(&server.base_url, AGENT_TOKEN).unwrap();
    let owner = MnemosyneRestClient::new(&server.base_url, OWNER_TOKEN).unwrap();

    // Re-remembering an existing fact is reported, not queued.
    let duplicate = agent
        .write_inbox(
            &private,
            &remember(
                "decision",
                "Team standup day",
                "The team  standup happens every monday at 10:00.",
            ),
        )
        .await
        .unwrap();
    assert_eq!(duplicate.outcome, CliProposalOutcome::Duplicate);
    assert_eq!(
        duplicate.duplicate_of.as_deref(),
        Some("decisions/standup-day.md")
    );
    assert_eq!(duplicate.duplicate_reason.as_deref(), Some("exact_match"));
    assert!(duplicate.inbox_path.is_none());

    // A contradiction is marked on the proposal…
    server.judge.push_answer(
        r#"{"relation": "contradicts", "entry_id": "E1", "reason": "different weekday"}"#,
    );
    let contradiction = agent
        .write_inbox(
            &private,
            &remember(
                "decision",
                "Team standup moved",
                "The team standup happens every Tuesday at 10:00.",
            ),
        )
        .await
        .unwrap();
    // The proposal is written at once; the judge looks at it afterwards.
    assert_eq!(contradiction.outcome, CliProposalOutcome::Proposed);
    assert!(contradiction.conflict_check_pending);
    assert!(contradiction.conflicts_with.is_empty());
    assert_eq!(
        server.service.run_pending_conflict_checks().await.unwrap(),
        1
    );
    let inbox = owner
        .list_inbox(&private, CliPage::default())
        .await
        .unwrap();
    let checked = inbox
        .items
        .iter()
        .find(|item| Some(item.path.as_str()) == contradiction.inbox_path.as_deref())
        .unwrap();
    assert_eq!(checked.conflicts_with, ["decisions/standup-day.md"]);
    assert!(!checked.conflict_check_pending);

    // …and accepting it keeps both, contested and pointing at each other.
    let accepted = owner
        .review_inbox(
            &private,
            &review(
                contradiction.inbox_path.as_deref().unwrap(),
                CliReviewDecision::Accept,
            ),
        )
        .await
        .unwrap();
    assert_eq!(accepted.status, "contested");
    assert_eq!(accepted.final_path, "decisions/team-standup-moved.md");
    assert_eq!(accepted.updated_paths, ["decisions/standup-day.md"]);
    let original = owner
        .read_entry(&private, "decisions/standup-day.md")
        .await
        .unwrap();
    assert_eq!(original.status, "contested");
    assert_eq!(
        original.extra.get("contested_by"),
        Some(&json!(["decisions/team-standup-moved.md"]))
    );

    // A refinement is flagged and can be merged into the existing entry.
    server.judge.push_answer(
        r#"{"relation": "refines", "entry_id": "E1", "reason": "adds the launch date"}"#,
    );
    let refinement = agent
        .write_inbox(
            &private,
            &remember(
                "project",
                "Atlas launch date",
                "Atlas launches on 2027-03-15; billing ships with it.",
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        server.service.run_pending_conflict_checks().await.unwrap(),
        1
    );
    let refinement_path = refinement.inbox_path.unwrap();
    let checked = owner.read_entry(&private, &refinement_path).await.unwrap();
    assert_eq!(
        checked.extra.get("refines"),
        Some(&json!("projects/atlas.md"))
    );

    // Edit keeps it in the inbox.
    let mut edit = review(&refinement_path, CliReviewDecision::Edit);
    edit.title = Some("Atlas launch date confirmed".to_owned());
    let edited = owner.review_inbox(&private, &edit).await.unwrap();
    assert_eq!(edited.status, "inbox");
    assert_eq!(edited.final_path, refinement_path);

    // Merge without `merge_into` is a client error.
    assert_eq!(
        owner
            .review_inbox(
                &private,
                &review(&refinement_path, CliReviewDecision::Merge)
            )
            .await
            .unwrap_err()
            .http_status(),
        Some(400)
    );
    let mut merge = review(&refinement_path, CliReviewDecision::Merge);
    merge.merge_into = Some("projects/atlas.md".to_owned());
    let merged = owner.review_inbox(&private, &merge).await.unwrap();
    assert_eq!(merged.final_path, "projects/atlas.md");
    assert_eq!(merged.status, "active");
    let archived_path = &merged.updated_paths[0];
    assert!(archived_path.starts_with("archive/inbox/"));

    let atlas = owner
        .read_entry(&private, "projects/atlas.md")
        .await
        .unwrap();
    assert!(atlas.body.contains("with the billing module."));
    assert!(atlas.body.contains("2027-03-15"));
    assert_eq!(atlas.sources, ["seed:fixture", "chat:session-9"]);
    let archived = owner.read_entry(&private, archived_path).await.unwrap();
    assert_eq!(archived.status, "archived");
    assert_eq!(
        archived.extra.get("merged_into"),
        Some(&json!("projects/atlas.md"))
    );
    assert!(
        owner
            .list_inbox(&private, CliPage::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );

    // Each review is one commit, with the conflict named in the message.
    let history = server
        .service
        .space_repository(&private)
        .unwrap()
        .history()
        .unwrap();
    assert!(history[0].starts_with("Merge inbox entry"));
    assert!(
        history
            .iter()
            .any(|message| message.contains("contests decisions/standup-day.md"))
    );
}

#[tokio::test]
async fn mcp_ingest_and_merge_tools() {
    let server = start().await;
    server.extractor.push_answer(r#"{"items": []}"#.to_owned());
    let http = reqwest::Client::new();
    let call = |name: &str, arguments: Value| {
        http.post(format!("{}/mcp", server.base_url))
            .bearer_auth(AGENT_TOKEN)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": name, "arguments": arguments }
            }))
            .send()
    };

    let reply: Value = call(
        "ingest",
        json!({
            "space": "private",
            "content": "Small talk about the weather.",
            "source_reference": "conversation-123"
        }),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    // The job is queued at once; the worker extracts it; `ingest_job` tells.
    let job = &reply["result"]["structuredContent"];
    assert_eq!(job["space_id"], "private", "{reply}");
    assert_eq!(job["state"], "queued");
    let job_id = job["job_id"].as_str().unwrap().to_owned();
    server.service.process_ingest_queue().await.unwrap();
    let reply: Value = call("ingest_job", json!({ "job_id": job_id }))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let report = &reply["result"]["structuredContent"]["report"];
    assert_eq!(report["parts"], 1, "{reply}");
    assert_eq!(report["proposed"], json!([]));
    assert_eq!(report["commits"], json!([]));

    // The agent-only role may propose but not review, merge included.
    let denied: Value = call(
        "review_inbox",
        json!({
            "space": "private",
            "action": "merge",
            "inbox_path": "inbox/anything.md",
            "merge_into": "projects/atlas.md"
        }),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(denied["error"]["code"], -32003, "{denied}");
    let denied: Value = call(
        "review_inbox",
        json!({
            "space": "private",
            "action": "draft_merge",
            "inbox_path": "inbox/anything.md",
            "merge_into": "projects/atlas.md"
        }),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(denied["error"]["code"], -32003, "{denied}");
}

#[tokio::test]
async fn the_chat_model_drafts_a_merge_that_the_reviewer_applies() {
    let server = start().await;
    let private = SpaceId::new("private").unwrap();
    let health = SpaceId::new("health").unwrap();
    let agent = MnemosyneRestClient::new(&server.base_url, AGENT_TOKEN).unwrap();
    let owner = MnemosyneRestClient::new(&server.base_url, OWNER_TOKEN).unwrap();

    let proposal = agent
        .write_inbox(
            &private,
            &remember(
                "project",
                "Atlas launch date",
                "Atlas launches on 2027-03-15.",
            ),
        )
        .await
        .unwrap();
    let inbox_path = proposal.inbox_path.unwrap();
    let draft_request = CliMergeDraftRequest {
        inbox_path: inbox_path.clone(),
        merge_into: "projects/atlas.md".to_owned(),
    };

    // Only reviewers may ask for a draft.
    assert_eq!(
        agent
            .draft_merge(&private, &draft_request)
            .await
            .unwrap_err()
            .http_status(),
        Some(403)
    );

    server
        .extractor
        .push_answer(r#"{"body": "Atlas launches on 2027-03-15 with the billing module.\n\n"}"#);
    let draft = owner.draft_merge(&private, &draft_request).await.unwrap();
    assert_eq!(
        draft.body,
        "Atlas launches on 2027-03-15 with the billing module.\n"
    );
    assert_eq!(draft.drafted_by, "scripted/scripted");
    let asked = server.extractor.requests().pop().unwrap();
    assert!(
        asked
            .user
            .contains("Atlas launches in March with the billing module.")
    );
    assert!(asked.user.contains("Atlas launches on 2027-03-15."));

    // A draft changes nothing.
    let atlas = owner
        .read_entry(&private, "projects/atlas.md")
        .await
        .unwrap();
    assert_eq!(
        atlas.body,
        "Atlas launches in March with the billing module.\n"
    );
    let waiting = owner.read_entry(&private, &inbox_path).await.unwrap();
    assert_eq!(waiting.status, "inbox");

    // There is nothing to draft into an entry that does not exist.
    let missing = CliMergeDraftRequest {
        merge_into: "projects/missing.md".to_owned(),
        ..draft_request.clone()
    };
    assert_eq!(
        owner
            .draft_merge(&private, &missing)
            .await
            .unwrap_err()
            .http_status(),
        Some(404)
    );

    // The reviewer merges with the draft as the body.
    let mut merge = review(&inbox_path, CliReviewDecision::Merge);
    merge.merge_into = Some("projects/atlas.md".to_owned());
    merge.body = Some(draft.body.clone());
    owner.review_inbox(&private, &merge).await.unwrap();
    let atlas = owner
        .read_entry(&private, "projects/atlas.md")
        .await
        .unwrap();
    assert_eq!(atlas.body, draft.body);

    // A private space reaches only the private chat model, which is unset here.
    let doctor = owner
        .write_inbox(&health, &remember("reference", "Doctor", "Dr. Petrosyan."))
        .await
        .unwrap();
    let mut accept = review(
        doctor.inbox_path.as_deref().unwrap(),
        CliReviewDecision::Accept,
    );
    accept.destination_path = Some("references/doctor.md".to_owned());
    owner.review_inbox(&health, &accept).await.unwrap();
    let doctor_update = agent
        .write_inbox(
            &health,
            &remember("reference", "Doctor", "Dr. Petrosyan, clinic on Abovyan."),
        )
        .await
        .unwrap();
    assert_eq!(
        owner
            .draft_merge(
                &health,
                &CliMergeDraftRequest {
                    inbox_path: doctor_update.inbox_path.unwrap(),
                    merge_into: "references/doctor.md".to_owned(),
                },
            )
            .await
            .unwrap_err()
            .http_status(),
        Some(503)
    );
}
