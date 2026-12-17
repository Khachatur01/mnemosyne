//! M3 over HTTP: ingest → inbox with quotes → dedupe → conflict marking →
//! review (accept into `contested`, merge, edit), with scripted models.

use std::sync::Arc;

use mnemosyne_cli::{
    CliIngestRequest, CliMergeDraftRequest, CliPage, CliProposalOutcome, CliReviewDecision,
    CliReviewInboxRequest, CliSourceFormat, CliWriteInboxRequest, MnemosyneRestClient,
};
use mnemosyne_ingest::IngestSettings;
use mnemosyne_llm::{
    HashingEmbedder, ModelRouter, ScriptedChatModel, ScriptedReaderAndJudge, ScriptedTranscriber,
};
use mnemosyne_okf::{Document, Frontmatter};
use mnemosyne_server::{MnemosyneService, ServerConfig, build_router};
use mnemosyne_store::{Committer, EntryPath, Vault};
use serde_json::{Value, json};
use tokio::net::TcpListener;

const OWNER_TOKEN: &str = "mnem_owner_ingest_secret_0001";

struct TestServer {
    base_url: String,
    service: Arc<MnemosyneService>,
    extractor: Arc<ScriptedChatModel>,
    judge: Arc<ScriptedChatModel>,
    transcriber: Arc<ScriptedTranscriber>,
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
    let state = directory.path().join("state");
    let mut config = ServerConfig::in_state_dir(&state);
    config.raw_archive_path = Some(state.join("raw"));
    config.owner_token = Some(OWNER_TOKEN.to_owned());
    config.owner_names = vec!["Khachatur".to_owned()];
    config.ingest = IngestSettings {
        duplicate_similarity: mnemosyne_core::Fraction::new(0.97).unwrap(),
        related_similarity: mnemosyne_core::Fraction::new(0.3).unwrap(),
        ..IngestSettings::default()
    };
    {
        let repository = Vault::init_or_open(&config.vault(), Committer::default()).unwrap();
        for (path, document) in [
            (
                "entries/decisions/standup-day.md",
                active(
                    "decision",
                    "Team standup day",
                    "The team standup happens every Monday at 10:00.\n",
                ),
            ),
            (
                "entries/projects/atlas.md",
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

    let extractor = Arc::new(ScriptedChatModel::new("scripted", []));
    let judge = Arc::new(ScriptedChatModel::new("judge", []));
    let router = ModelRouter::default()
        .with_chat_model(Arc::new(ScriptedReaderAndJudge::new(
            extractor.clone(),
            judge.clone(),
        )))
        .with_embedder(Arc::new(HashingEmbedder::new(512)));
    let transcriber = Arc::new(ScriptedTranscriber::default());
    let router = router.with_transcriber(transcriber.clone());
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
        transcriber,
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
        extra: Default::default(),
    }
}

const NOTES: &str = "Call with Aram, 14 Dec.\n\nAram: I'll send the pitch deck by Friday.\nKhachatur: I prefer the demo on the ephen VPS.\n";

#[tokio::test]
async fn ingest_extracts_quoted_proposals_once() {
    let server = start().await;
    let owner = MnemosyneRestClient::new(&server.base_url, OWNER_TOKEN).unwrap();
    owner
        .administer(&json!({
            "action": "set_instructions",
            "task": "extraction",
            "text": "Skip small talk."
        }))
        .await
        .unwrap();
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
    // The source is queued at once and extracted by the worker.
    let job = owner.ingest(&request).await.unwrap();
    assert_eq!(job.state, "queued");
    assert_eq!(job.parts_total, 1);
    assert!(job.report.is_none());
    assert_eq!(server.service.process_ingest_queue().await.unwrap(), 1);
    let job = owner.ingest_job(&job.job_id).await.unwrap();
    assert_eq!(job.state, "done", "{job:#?}");
    assert_eq!(job.parts_done, 1);
    let report = job.report.clone().unwrap();
    assert_eq!(report.proposed.len(), 2, "{report:#?}");
    assert!(report.rejected.is_empty());
    assert_eq!(report.commits.len(), 1);
    // The configured owner name corrects the model's attribution.
    assert_eq!(report.proposed[1].attribution.as_str(), "stated-by-owner");
    assert!(
        server.extractor.requests()[0]
            .user
            .contains("Owner: Khachatur")
    );
    assert!(
        server.extractor.requests()[0]
            .system
            .ends_with("always hold:\nSkip small talk.")
    );

    assert_eq!(
        owner
            .ingest_jobs(CliPage::default())
            .await
            .unwrap()
            .jobs
            .len(),
        1
    );
    let inbox = owner.list_inbox(CliPage::default()).await.unwrap();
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

    let again = owner.ingest(&request).await.unwrap();
    server.service.process_ingest_queue().await.unwrap();
    let again = owner.ingest_job(&again.job_id).await.unwrap();
    assert!(again.report.unwrap().already_ingested);
    assert_eq!(server.extractor.requests().len(), 1);

    // Secrets never reach the archive or the repository.
    let mut leaky = request.clone();
    leaky.content = "token ghp_abcdefghijklmnopqrstuvwxyz0123456789".to_owned();
    assert_eq!(
        owner.ingest(&leaky).await.unwrap_err().http_status(),
        Some(400)
    );
}

#[tokio::test]
async fn duplicates_contradictions_merges_and_edits() {
    let server = start().await;
    let owner = MnemosyneRestClient::new(&server.base_url, OWNER_TOKEN).unwrap();

    // Re-remembering an existing fact is reported, not queued.
    let duplicate = owner
        .write_inbox(&remember(
            "decision",
            "Team standup day",
            "The team  standup happens every monday at 10:00.",
        ))
        .await
        .unwrap();
    assert_eq!(duplicate.outcome, CliProposalOutcome::Duplicate);
    assert_eq!(
        duplicate.duplicate_of.as_deref(),
        Some("entries/decisions/standup-day.md")
    );
    assert_eq!(duplicate.duplicate_reason.as_deref(), Some("exact_match"));
    assert!(duplicate.inbox_path.is_none());

    // A contradiction is marked on the proposal…
    server.judge.push_answer(
        r#"{"relation": "contradicts", "entry_id": "E1", "reason": "different weekday"}"#,
    );
    let contradiction = owner
        .write_inbox(&remember(
            "decision",
            "Team standup moved",
            "The team standup happens every Tuesday at 10:00.",
        ))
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
    let inbox = owner.list_inbox(CliPage::default()).await.unwrap();
    let checked = inbox
        .items
        .iter()
        .find(|item| Some(item.path.as_str()) == contradiction.inbox_path.as_deref())
        .unwrap();
    assert_eq!(checked.conflicts_with, ["entries/decisions/standup-day.md"]);
    assert!(!checked.conflict_check_pending);

    // …and accepting it keeps both, contested and pointing at each other.
    let accepted = owner
        .review_inbox(&review(
            contradiction.inbox_path.as_deref().unwrap(),
            CliReviewDecision::Accept,
        ))
        .await
        .unwrap();
    assert_eq!(accepted.status, "contested");
    assert_eq!(
        accepted.final_path,
        "entries/decisions/team-standup-moved.md"
    );
    assert_eq!(accepted.updated_paths, ["entries/decisions/standup-day.md"]);
    let original = owner
        .read_entry("entries/decisions/standup-day.md")
        .await
        .unwrap();
    assert_eq!(original.status, "contested");
    assert_eq!(
        original.extra.get("contested_by"),
        Some(&json!(["entries/decisions/team-standup-moved.md"]))
    );

    // A refinement is flagged and can be merged into the existing entry.
    server.judge.push_answer(
        r#"{"relation": "refines", "entry_id": "E1", "reason": "adds the launch date"}"#,
    );
    let refinement = owner
        .write_inbox(&remember(
            "project",
            "Atlas launch date",
            "Atlas launches on 2027-03-15; billing ships with it.",
        ))
        .await
        .unwrap();
    assert_eq!(
        server.service.run_pending_conflict_checks().await.unwrap(),
        1
    );
    let refinement_path = refinement.inbox_path.unwrap();
    let checked = owner.read_entry(&refinement_path).await.unwrap();
    assert_eq!(
        checked.extra.get("refines"),
        Some(&json!("entries/projects/atlas.md"))
    );

    // Edit keeps it in the inbox.
    let mut edit = review(&refinement_path, CliReviewDecision::Edit);
    edit.title = Some("Atlas launch date confirmed".to_owned());
    let edited = owner.review_inbox(&edit).await.unwrap();
    assert_eq!(edited.status, "inbox");
    assert_eq!(edited.final_path, refinement_path);

    // Merge without `merge_into` is a client error.
    assert_eq!(
        owner
            .review_inbox(&review(&refinement_path, CliReviewDecision::Merge))
            .await
            .unwrap_err()
            .http_status(),
        Some(400)
    );
    let mut merge = review(&refinement_path, CliReviewDecision::Merge);
    merge.merge_into = Some("entries/projects/atlas.md".to_owned());
    let merged = owner.review_inbox(&merge).await.unwrap();
    assert_eq!(merged.final_path, "entries/projects/atlas.md");
    assert_eq!(merged.status, "active");
    assert!(merged.updated_paths.is_empty(), "no archived copy");

    let atlas = owner.read_entry("entries/projects/atlas.md").await.unwrap();
    assert!(atlas.body.contains("with the billing module."));
    assert!(atlas.body.contains("2027-03-15"));
    assert_eq!(atlas.sources, ["seed:fixture", "chat:session-9"]);
    assert!(
        owner.read_entry(&refinement_path).await.is_err(),
        "the merged proposal is gone"
    );
    assert!(
        owner
            .list_inbox(CliPage::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );

    // Each review is one commit, with the conflict named in the message.
    let history = server.service.vault().history().unwrap();
    assert!(history[0].starts_with("Merge inbox entry"));
    assert!(
        history
            .iter()
            .any(|message| message.contains("contests entries/decisions/standup-day.md"))
    );
}

#[tokio::test]
async fn mcp_ingest_and_merge_tools() {
    let server = start().await;
    server.extractor.push_answer(r#"{"items": []}"#.to_owned());
    let http = reqwest::Client::new();
    let call = |name: &str, arguments: Value| {
        http.post(format!("{}/mcp", server.base_url))
            .bearer_auth(OWNER_TOKEN)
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
    assert_eq!(job["state"], "queued", "{reply}");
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

    // Merging over MCP takes the same arguments as over REST.
    let refused: Value = call(
        "review_inbox",
        json!({
            "action": "merge",
            "inbox_path": "inbox/anything.md",
            "merge_into": "entries/projects/atlas.md"
        }),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(refused["error"]["code"], -32004, "{refused}");
}

#[tokio::test]
async fn the_chat_model_drafts_a_merge_that_the_reviewer_applies() {
    let server = start().await;
    let owner = MnemosyneRestClient::new(&server.base_url, OWNER_TOKEN).unwrap();

    let proposal = owner
        .write_inbox(&remember(
            "project",
            "Atlas launch date",
            "Atlas launches on 2027-03-15.",
        ))
        .await
        .unwrap();
    let inbox_path = proposal.inbox_path.unwrap();
    let draft_request = CliMergeDraftRequest {
        inbox_path: inbox_path.clone(),
        merge_into: "entries/projects/atlas.md".to_owned(),
    };

    server
        .extractor
        .push_answer(r#"{"body": "Atlas launches on 2027-03-15 with the billing module.\n\n"}"#);
    let draft = owner.draft_merge(&draft_request).await.unwrap();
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
    let atlas = owner.read_entry("entries/projects/atlas.md").await.unwrap();
    assert_eq!(
        atlas.body,
        "Atlas launches in March with the billing module.\n"
    );
    let waiting = owner.read_entry(&inbox_path).await.unwrap();
    assert_eq!(waiting.status, "inbox");

    // There is nothing to draft into an entry that does not exist.
    let missing = CliMergeDraftRequest {
        merge_into: "entries/projects/missing.md".to_owned(),
        ..draft_request.clone()
    };
    assert_eq!(
        owner.draft_merge(&missing).await.unwrap_err().http_status(),
        Some(404)
    );

    // The reviewer merges with the draft as the body.
    let mut merge = review(&inbox_path, CliReviewDecision::Merge);
    merge.merge_into = Some("entries/projects/atlas.md".to_owned());
    merge.body = Some(draft.body.clone());
    owner.review_inbox(&merge).await.unwrap();
    let atlas = owner.read_entry("entries/projects/atlas.md").await.unwrap();
    assert_eq!(atlas.body, draft.body);
}

#[tokio::test]
async fn any_file_is_read_transcribed_or_refused_by_the_server() {
    use mnemosyne_cli::CliFile;

    let server = start().await;
    let owner = MnemosyneRestClient::new(&server.base_url, OWNER_TOKEN).unwrap();
    let file = |name: &str, media_type: Option<&str>, bytes: &[u8]| CliFile {
        file_name: name.to_owned(),
        media_type: media_type.map(str::to_owned),
        bytes: bytes.to_vec(),
    };

    // A voice note: transcribed, then extracted like any text.
    server
        .transcriber
        .push_transcript("Remind me that Aram sends the deck by Friday.");
    let voice = owner
        .ingest_file(
            file("file_7.oga", Some("audio/ogg"), b"OggS voice"),
            Some("telegram"),
            Some("chat-1/message-7"),
            false,
        )
        .await
        .unwrap();
    assert_eq!(voice.read_as, "audio");
    assert_eq!(
        voice.transcript.as_deref(),
        Some("Remind me that Aram sends the deck by Friday.")
    );
    assert_eq!(
        voice.transcribed_by.as_deref(),
        Some("scripted/transcriber")
    );
    let heard = server.transcriber.heard();
    assert_eq!(heard[0].file_name, "file_7.ogg");
    assert_eq!(heard[0].bytes, b"OggS voice");
    server.extractor.push_answer(
        json!({ "items": [{
            "entry_type": "commitment",
            "title": "Aram sends the deck",
            "body": "Aram sends the deck by Friday.",
            "attribution": "stated-by-other",
            "speaker": null,
            "quotes": ["Aram sends the deck by Friday."],
            "due": null,
            "stale_after": null,
            "confidence": 0.9
        }]})
        .to_string(),
    );
    server.service.process_ingest_queue().await.unwrap();
    let job = owner.ingest_job(&voice.job.job_id).await.unwrap();
    assert_eq!(job.report.unwrap().proposed.len(), 1, "from the transcript");
    let inbox = owner.list_inbox(CliPage::default()).await.unwrap();
    let proposal = inbox
        .items
        .iter()
        .find(|item| item.path == "inbox/aram-sends-the-deck.md")
        .unwrap();
    assert!(
        proposal
            .sources
            .contains(&"telegram:chat-1/message-7".to_owned())
    );

    // Text is read as it is; Markdown by its extension.
    let notes = owner
        .ingest_file(
            file("plan.md", None, b"# Plan\nShip Atlas."),
            None,
            None,
            false,
        )
        .await
        .unwrap();
    assert_eq!(notes.read_as, "markdown");
    assert!(notes.transcript.is_none());

    // What the server cannot read is refused with the reason.
    let refused = owner
        .ingest_file(
            file("photo.jpg", Some("image/jpeg"), b"\xFF\xD8\xFF\x00"),
            None,
            None,
            false,
        )
        .await
        .unwrap_err();
    assert_eq!(refused.http_status(), Some(415));
    assert!(refused.to_string().contains("image/jpeg"), "{refused}");

    // Transcription alone; text is not audio.
    server.transcriber.push_transcript("Hello there.");
    let transcript = owner
        .transcribe(file("memo.mp3", None, b"ID3 memo"))
        .await
        .unwrap();
    assert_eq!(transcript.text, "Hello there.");
    let not_audio = owner
        .transcribe(file("notes.txt", None, b"plain"))
        .await
        .unwrap_err();
    assert_eq!(not_audio.http_status(), Some(415));

    // Too large files are refused before anything is read.
    let huge = owner
        .ingest_file(
            file(
                "huge.txt",
                None,
                &vec![b'a'; mnemosyne_server::MAX_FILE_BYTES + 1],
            ),
            None,
            None,
            false,
        )
        .await
        .unwrap_err();
    assert_eq!(huge.http_status(), Some(413));

    // MCP takes the file base64-encoded.
    let reply: Value = reqwest::Client::new()
        .post(format!("{}/mcp", server.base_url))
        .bearer_auth(OWNER_TOKEN)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "ingest_file", "arguments": {
                "file_name": "note.txt",
                "content_base64": "VGhlIHN0YW5kdXAgbW92ZXMgdG8gVHVlc2RheS4="
            } }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let result = &reply["result"]["structuredContent"];
    assert_eq!(result["read_as"], "text", "{reply}");
    assert_eq!(result["job"]["state"], "queued");
}
