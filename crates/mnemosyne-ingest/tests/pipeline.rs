//! End-to-end ingestion against a real git space, raw archive and Turso index,
//! with a scripted chat model and the local hashing embedder.

use std::sync::Arc;
use std::time::Duration;

use chrono::{TimeZone, Utc};
use mnemosyne_core::{ClaimAttribution, SpaceId};
use mnemosyne_index::{IndexStorage, SearchQuery, TursoIndex};
use mnemosyne_ingest::{
    CheckedRelation, ConflictCheck, DuplicateReason, IndexEmbedder, IngestError, IngestOptions,
    IngestPipeline, IngestSettings, Proposal, SourceFormat, SourceInput, SpaceTarget,
};
use mnemosyne_llm::{
    ChatModel, ChatRequest, ChatResponse, HashingEmbedder, LlmError, LlmFuture, LlmTask,
    ModelRouter, ScriptedChatModel, ScriptedReaderAndJudge,
};
use mnemosyne_okf::{Document, Frontmatter};
use mnemosyne_store::{Committer, EntryPath, RawArchive, SpaceRepository};
use serde_json::json;
use tokio::sync::Notify;

struct Fixture {
    _directory: tempfile::TempDir,
    space_id: SpaceId,
    repository: SpaceRepository,
    archive: Arc<RawArchive>,
    index: Arc<TursoIndex>,
    extractor: Arc<ScriptedChatModel>,
    judge: Arc<ScriptedChatModel>,
    pipeline: IngestPipeline,
}

async fn fixture(seed: &[(&str, Document)]) -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let space_id = SpaceId::new("private").unwrap();
    let repository =
        SpaceRepository::init_or_open(&directory.path().join("space"), Committer::default())
            .unwrap();
    for (path, document) in seed {
        repository
            .write(&EntryPath::new(path).unwrap(), document, "seed")
            .unwrap();
    }
    let archive = Arc::new(RawArchive::open(&directory.path().join("raw")).unwrap());
    let index = Arc::new(TursoIndex::open_in_memory().await.unwrap());
    index.migrate().await.unwrap();

    let embedder = Arc::new(HashingEmbedder::new(512));
    index
        .rebuild_space(
            &space_id,
            &repository,
            Some(&IndexEmbedder::new(embedder.clone())),
        )
        .await
        .unwrap();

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
        .with_embedder(embedder);
    let settings = IngestSettings {
        duplicate_similarity: mnemosyne_core::Fraction::new(0.97).unwrap(),
        related_similarity: mnemosyne_core::Fraction::new(0.4).unwrap(),
        ..IngestSettings::default()
    };
    let pipeline = IngestPipeline::new(Some(archive.clone()), router, index.clone(), settings);
    Fixture {
        _directory: directory,
        space_id,
        repository,
        archive,
        index,
        extractor,
        judge,
        pipeline,
    }
}

impl Fixture {
    fn target(&self) -> SpaceTarget<'_> {
        SpaceTarget {
            space_id: &self.space_id,
            repository: &self.repository,
            private: false,
        }
    }
}

const TRANSCRIPT: &str = r#"{"messages": [
  {"speaker": "Aram", "text": "I'll send the pitch deck to you by Friday.", "sent_at": "2026-12-14T09:00:00Z"},
  {"speaker": "Khachatur", "text": "Great. We decided to host the demo on the ephen VPS.", "sent_at": "2026-12-14T09:01:00Z"}
]}"#;

fn transcript_source() -> SourceInput {
    SourceInput {
        source_kind: "telegram".to_owned(),
        source_reference: "chat-42/messages-100-101".to_owned(),
        format: SourceFormat::ChatJson,
        payload: TRANSCRIPT.as_bytes().to_vec(),
        captured_at: Utc.with_ymd_and_hms(2026, 12, 14, 10, 0, 0).unwrap(),
    }
}

fn extraction_answer() -> String {
    json!({ "items": [
        {
            "entry_type": "commitment",
            "title": "Aram sends the pitch deck",
            "body": "Aram will send the pitch deck to Khachatur by Friday 2026-12-18.",
            "attribution": "stated-by-owner",
            "speaker": "Aram",
            "quotes": ["I'll send the pitch deck to you by Friday."],
            "due": "2026-12-18",
            "stale_after": null,
            "confidence": 0.92
        },
        {
            "entry_type": "decision",
            "title": "Demo hosted on the ephen VPS",
            "body": "The demo will be hosted on the ephen VPS.",
            "attribution": "stated-by-owner",
            "speaker": "Khachatur",
            "quotes": ["We decided to host the demo on the ephen VPS."],
            "due": null,
            "stale_after": null,
            "confidence": 0.8
        },
        {
            "entry_type": "event",
            "title": "Invented meeting",
            "body": "There is a meeting on Monday.",
            "attribution": "stated-by-other",
            "speaker": "Aram",
            "quotes": ["Let's meet on Monday"],
            "due": null,
            "stale_after": null,
            "confidence": 0.9
        },
        {
            "entry_type": "gossip",
            "title": "Unsupported type",
            "body": "Something.",
            "attribution": "ai-inferred",
            "speaker": null,
            "quotes": ["Great."],
            "due": null,
            "stale_after": null,
            "confidence": 0.9
        }
    ]})
    .to_string()
}

fn active_entry(entry_type: &str, title: &str, body: &str) -> Document {
    let mut frontmatter = Frontmatter::new(entry_type);
    frontmatter.title = Some(title.to_owned());
    frontmatter.status = Some("active".to_owned());
    Document::new(frontmatter, body)
}

#[tokio::test]
async fn ingests_a_transcript_into_one_verified_inbox_commit() {
    let fixture = fixture(&[]).await;
    fixture.extractor.push_answer(extraction_answer());
    let options = IngestOptions {
        owner_names: vec!["Khachatur".to_owned()],
        force: false,
        progress: None,
    };

    let report = fixture
        .pipeline
        .ingest_source(&fixture.target(), "alice", transcript_source(), &options)
        .await
        .unwrap();

    assert_eq!(report.parts, 1);
    assert!(!report.raw_already_archived);
    assert_eq!(report.extracted_by.as_deref(), Some("scripted/scripted"));
    assert_eq!(report.proposed.len(), 2, "{report:#?}");
    assert_eq!(report.rejected.len(), 2);
    assert!(
        report
            .rejected
            .iter()
            .any(|item| item.reason.contains("verbatim"))
    );
    assert!(
        report
            .rejected
            .iter()
            .any(|item| item.reason.contains("gossip"))
    );
    assert_eq!(report.commits.len(), 1);

    // The prompt fenced the normalized transcript and named the owner.
    let requests = fixture.extractor.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].user.contains("Owner: Khachatur"));
    assert!(
        requests[0]
            .user
            .contains("[2026-12-14 09:00] Aram: I'll send the pitch deck")
    );
    assert!(requests[0].user.contains("<<end-source-"));

    let commitment = &report.proposed[0];
    assert_eq!(commitment.inbox_path, "inbox/aram-sends-the-pitch-deck.md");
    assert_eq!(
        commitment.target_path,
        "commitments/aram-sends-the-pitch-deck.md"
    );
    // The model claimed the owner said it; the speaker says otherwise.
    assert_eq!(commitment.attribution, ClaimAttribution::StatedByOther);
    assert_eq!(
        report.proposed[1].attribution,
        ClaimAttribution::StatedByOwner
    );

    let document = fixture
        .repository
        .read(&EntryPath::new(&commitment.inbox_path).unwrap())
        .unwrap();
    let frontmatter = &document.frontmatter;
    assert_eq!(frontmatter.status.as_deref(), Some("inbox"));
    assert_eq!(frontmatter.author.as_deref(), Some("alice"));
    assert_eq!(
        frontmatter.sources,
        [
            format!("raw:{}", report.raw_content_id),
            "telegram:chat-42/messages-100-101".to_owned()
        ]
    );
    let rendered = document.render().unwrap();
    assert!(rendered.contains("quotes:"));
    assert!(rendered.contains("due: 2026-12-18"));
    assert!(rendered.contains("extracted_by: scripted/scripted"));

    // Raw payload archived verbatim, one commit for the whole source.
    let content_id = report.raw_content_id.parse().unwrap();
    let (metadata, payload) = fixture.archive.read(&content_id).unwrap();
    assert_eq!(payload, TRANSCRIPT.as_bytes());
    assert_eq!(metadata.source_kind, "telegram");
    let history = fixture.repository.history().unwrap();
    assert!(
        history[0]
            .starts_with("Ingest telegram:chat-42/messages-100-101 (part 1/1): 2 proposal(s)")
    );

    // Proposals are indexed as inbox entries.
    let mut query = SearchQuery::new(
        vec![fixture.space_id.clone()],
        "pitch deck",
        Utc::now().date_naive(),
    );
    query.include_inbox = true;
    let hits = fixture.index.search(&query).await.unwrap();
    assert_eq!(hits[0].path.as_str(), "inbox/aram-sends-the-pitch-deck.md");

    // Ingesting the same payload again is a no-op without calling the model.
    let again = fixture
        .pipeline
        .ingest_source(&fixture.target(), "alice", transcript_source(), &options)
        .await
        .unwrap();
    assert!(again.already_ingested);
    assert!(again.raw_already_archived);
    assert!(again.proposed.is_empty());
    assert_eq!(fixture.extractor.requests().len(), 1);

    // Forcing re-extraction finds the exact duplicates already in the inbox.
    fixture.extractor.push_answer(extraction_answer());
    let forced = fixture
        .pipeline
        .ingest_source(
            &fixture.target(),
            "alice",
            transcript_source(),
            &IngestOptions {
                force: true,
                ..options
            },
        )
        .await
        .unwrap();
    assert!(forced.proposed.is_empty());
    assert_eq!(forced.duplicates.len(), 2);
    assert!(
        forced
            .duplicates
            .iter()
            .all(|duplicate| duplicate.reason == DuplicateReason::ExactMatch)
    );
    assert!(forced.commits.is_empty());
}

#[tokio::test]
async fn contradictions_and_refinements_are_marked_for_review() {
    let fixture = fixture(&[
        (
            "decisions/standup-day.md",
            active_entry(
                "decision",
                "Team standup day",
                "The team standup happens every Monday at 10:00.\n",
            ),
        ),
        (
            "preferences/coffee.md",
            active_entry(
                "preference",
                "Coffee order",
                "Khachatur drinks espresso without sugar.\n",
            ),
        ),
    ])
    .await;
    fixture
        .judge
        .push_answer(r#"{"relation": "contradicts", "entry_id": "E1", "reason": "different day"}"#);
    // A judge naming an id it was not offered is ignored, never trusted.
    fixture
        .judge
        .push_answer(r#"{"relation": "duplicate", "entry_id": "E7", "reason": "forged"}"#);

    let proposals = vec![
        Proposal::new(
            "decision",
            "Team standup day",
            "The team standup happens every Tuesday at 10:00.",
            ClaimAttribution::StatedByOwner,
        ),
        Proposal::new(
            "preference",
            "Coffee order",
            "Khachatur drinks espresso without sugar, double shot.",
            ClaimAttribution::StatedByOwner,
        ),
    ];
    let report = fixture
        .pipeline
        .propose_batch(
            &fixture.target(),
            "alice",
            proposals,
            "Remember two things",
            ConflictCheck::Now,
        )
        .await
        .unwrap();

    assert_eq!(report.proposed.len(), 2, "{report:#?}");
    assert_eq!(
        report.proposed[0].conflicts_with,
        ["decisions/standup-day.md"]
    );
    assert_eq!(report.proposed[1].conflicts_with, Vec::<String>::new());
    assert_eq!(report.warnings.len(), 1);
    assert!(report.warnings[0].contains("not offered"));

    let judge_requests = fixture.judge.requests();
    assert_eq!(judge_requests.len(), 2);
    assert!(judge_requests[0].user.contains("every Monday"));

    let marked = fixture
        .repository
        .read(&EntryPath::new(&report.proposed[0].inbox_path).unwrap())
        .unwrap();
    assert!(
        marked
            .render()
            .unwrap()
            .contains("conflicts_with:\n- decisions/standup-day.md")
    );
}

#[tokio::test]
async fn near_identical_entries_are_semantic_duplicates() {
    let fixture = fixture(&[(
        "references/vps.md",
        active_entry(
            "reference",
            "Ephen VPS address",
            "The ephen VPS is reachable at vps.ephen.net over SSH.\n",
        ),
    )])
    .await;
    let mut proposal = Proposal::new(
        "reference",
        "Ephen VPS address",
        "the ephen VPS  is reachable at vps.ephen.net over ssh.",
        ClaimAttribution::AiInferred,
    );
    proposal.sources = vec!["mcp:claude".to_owned()];
    let report = fixture
        .pipeline
        .propose_batch(
            &fixture.target(),
            "agent",
            vec![proposal],
            "Remember VPS",
            ConflictCheck::Now,
        )
        .await
        .unwrap();
    assert!(report.proposed.is_empty());
    assert_eq!(report.duplicates[0].reason, DuplicateReason::ExactMatch);

    let reworded = Proposal::new(
        "reference",
        "Ephen VPS address",
        "The ephen VPS is reachable at vps.ephen.net over SSH!",
        ClaimAttribution::AiInferred,
    );
    let report = fixture
        .pipeline
        .propose_batch(
            &fixture.target(),
            "agent",
            vec![reworded],
            "Remember VPS",
            ConflictCheck::Now,
        )
        .await
        .unwrap();
    assert!(report.proposed.is_empty(), "{report:#?}");
    assert_eq!(report.duplicates[0].reason, DuplicateReason::SimilarEntry);
    assert_eq!(report.duplicates[0].existing_path, "references/vps.md");
    assert!(fixture.judge.requests().is_empty());
}

#[tokio::test]
async fn refuses_secrets_unusable_answers_and_unrouted_private_spaces() {
    let fixture = fixture(&[]).await;

    let mut leaky = transcript_source();
    leaky.format = SourceFormat::Text;
    leaky.payload = b"deploy key: sk-ant-api03-abcdefghijklmnopqrstuvwxyz".to_vec();
    assert!(matches!(
        fixture
            .pipeline
            .ingest_source(&fixture.target(), "alice", leaky, &IngestOptions::default())
            .await,
        Err(IngestError::InvalidSource(reason)) if reason.contains("Anthropic API key")
    ));

    fixture
        .extractor
        .push_answer("Sorry, I can only summarise.".to_owned());
    let report = fixture
        .pipeline
        .ingest_source(
            &fixture.target(),
            "alice",
            transcript_source(),
            &IngestOptions::default(),
        )
        .await
        .unwrap();
    assert!(report.proposed.is_empty());
    assert_eq!(
        report.rejected[0].raw_output.as_deref(),
        Some("Sorry, I can only summarise.")
    );
    assert!(report.commits.is_empty());

    let private = SpaceTarget {
        private: true,
        ..fixture.target()
    };
    let mut other_source = transcript_source();
    other_source.source_reference = "chat-99".to_owned();
    other_source.payload = b"Private health note".to_vec();
    other_source.format = SourceFormat::Text;
    assert!(matches!(
        fixture
            .pipeline
            .ingest_source(
                &private,
                "alice",
                other_source.clone(),
                &IngestOptions::default()
            )
            .await,
        Err(IngestError::Llm(LlmError::Unrouted(LlmTask::PrivateChat)))
    ));
    // Nothing reached the archive for the refused private source.
    let content_id = mnemosyne_store::RawContentId::from_bytes(&other_source.payload);
    assert!(!fixture.archive.exists(&content_id));
}

#[tokio::test]
async fn progress_is_reported_per_part_and_can_stop_an_ingest() {
    use std::sync::{Arc, Mutex};
    let fixture = fixture(&[]).await;
    fixture.extractor.push_answer(extraction_answer());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorder = seen.clone();
    let options = IngestOptions {
        progress: Some(mnemosyne_ingest::Progress(Arc::new(move |done, total| {
            recorder.lock().unwrap().push((done, total));
            Box::pin(async { true })
        }))),
        ..IngestOptions::default()
    };
    fixture
        .pipeline
        .ingest_source(&fixture.target(), "alice", transcript_source(), &options)
        .await
        .unwrap();
    assert_eq!(seen.lock().unwrap().as_slice(), [(0, 1)]);

    let stop = IngestOptions {
        progress: Some(mnemosyne_ingest::Progress(Arc::new(|_, _| {
            Box::pin(async { false })
        }))),
        force: true,
        ..IngestOptions::default()
    };
    let stopped = fixture
        .pipeline
        .ingest_source(&fixture.target(), "alice", transcript_source(), &stop)
        .await
        .unwrap();
    assert_eq!(stopped.stopped_after, Some(0));
    assert!(stopped.commits.is_empty());

    // The quick check refuses what ingest would refuse, without a model.
    let pipeline = &fixture.pipeline;
    assert_eq!(
        pipeline.check_source(false, &transcript_source()).unwrap(),
        1
    );
    let mut leaky = transcript_source();
    leaky.payload = b"token: ghp_0123456789abcdefghijklmnopqrstuvwxyz".to_vec();
    assert!(pipeline.check_source(false, &leaky).is_err());
    assert!(
        pipeline.check_source(true, &transcript_source()).is_err(),
        "no private model is routed"
    );
}

#[tokio::test]
async fn private_spaces_reach_only_the_private_models() {
    let fixture = fixture(&[]).await;
    let local = Arc::new(ScriptedChatModel::new("local", [extraction_answer()]));
    let router = ModelRouter::default()
        .with_chat_model(
            LlmTask::Chat,
            Arc::new(ScriptedReaderAndJudge::new(
                fixture.extractor.clone(),
                fixture.judge.clone(),
            )),
        )
        .with_chat_model(LlmTask::PrivateChat, local.clone())
        .with_embedder(Arc::new(HashingEmbedder::new(512)));
    fixture.pipeline.reconfigure(
        router,
        IngestSettings::default(),
        fixture.pipeline.entry_types(),
    );
    let private = SpaceTarget {
        private: true,
        ..fixture.target()
    };
    let report = fixture
        .pipeline
        .ingest_source(
            &private,
            "alice",
            transcript_source(),
            &IngestOptions::default(),
        )
        .await
        .unwrap();
    assert!(!report.proposed.is_empty());
    assert_eq!(report.extracted_by.as_deref(), Some("local/local"));
    assert!(fixture.extractor.requests().is_empty());
    assert!(fixture.judge.requests().is_empty());
    // No private embedding model: the ordinary one is not used instead.
    assert_eq!(
        fixture.pipeline.embed(true, "anything").await.unwrap(),
        None
    );
    assert!(
        fixture
            .pipeline
            .embed(false, "anything")
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn markdown_quotes_match_and_repeats_and_misquotes_are_reported() {
    let fixture = fixture(&[]).await;
    let mut source = transcript_source();
    source.source_reference = "notes.md".to_owned();
    source.format = SourceFormat::Text;
    source.payload = b"## Ephen --- Automation\n\n- **Your savings** were being spent.\n".to_vec();
    let saving = json!({
        "entry_type": "decision",
        "title": "Savings were being spent",
        "body": "Savings were being spent on the project.",
        "attribution": "stated-by-owner",
        "quotes": ["Your savings were being spent."],
        "confidence": 0.9
    });
    let invented = json!({
        "entry_type": "decision",
        "title": "Invented",
        "body": "Something the source never says.",
        "attribution": "stated-by-owner",
        "quotes": ["The source never says this."],
        "confidence": 0.9
    });
    fixture.extractor.push_answer(
        json!({ "items": [saving.clone(), saving.clone(), saving, invented] }).to_string(),
    );
    let report = fixture
        .pipeline
        .ingest_source(
            &fixture.target(),
            "alice",
            source,
            &IngestOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(report.proposed.len(), 1, "{report:?}");
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("repeated 2 item(s)")),
        "{:?}",
        report.warnings
    );
    assert_eq!(report.rejected.len(), 1);
    assert!(
        report.rejected[0]
            .reason
            .contains("“The source never says this.”")
    );
}

#[tokio::test]
async fn each_part_is_committed_before_the_next_is_read() {
    let fixture = fixture(&[]).await;
    let router = ModelRouter::default()
        .with_chat_model(
            LlmTask::Chat,
            Arc::new(ScriptedReaderAndJudge::new(
                fixture.extractor.clone(),
                fixture.judge.clone(),
            )),
        )
        .with_embedder(Arc::new(HashingEmbedder::new(512)));
    let settings = IngestSettings {
        max_part_chars: std::num::NonZeroUsize::new(80).unwrap(),
        duplicate_similarity: mnemosyne_core::Fraction::new(0.9).unwrap(),
        ..IngestSettings::default()
    };
    fixture
        .pipeline
        .reconfigure(router, settings, fixture.pipeline.entry_types());
    let first = "We decided to host the demo on the ephen VPS in Frankfurt.";
    let second = "Again: the demo is hosted on the ephen VPS in Frankfurt.";
    let third = "Aram prefers tea over coffee in the mornings.";
    let item = |title: &str, quote: &str, entry_type: &str| {
        json!({ "items": [{
            "entry_type": entry_type,
            "title": title,
            "body": "The demo will be hosted on the ephen VPS in Frankfurt for the whole team.",
            "attribution": "stated-by-owner",
            "quotes": [quote],
            "confidence": 0.9
        }] })
        .to_string()
    };
    fixture
        .extractor
        .push_answer(item("Demo hosted on the ephen VPS", first, "decision"));
    fixture.extractor.push_answer(item(
        "The demo is hosted on the ephen VPS",
        second,
        "decision",
    ));
    let mut source = transcript_source();
    source.format = SourceFormat::Text;
    source.payload = format!("{first}\n\n{second}\n\n{third}").into_bytes();
    let read_two_parts = IngestOptions {
        progress: Some(mnemosyne_ingest::Progress(Arc::new(|done, _| {
            Box::pin(async move { done < 2 })
        }))),
        ..IngestOptions::default()
    };
    let report = fixture
        .pipeline
        .ingest_source(&fixture.target(), "alice", source, &read_two_parts)
        .await
        .unwrap();
    assert_eq!(report.parts, 3);
    assert_eq!(
        report.stopped_after,
        Some(2),
        "the third part was never read"
    );
    assert_eq!(report.proposed.len(), 1, "{report:?}");
    assert_eq!(
        report.commits.len(),
        1,
        "only the first part proposed something new"
    );
    // The reworded repeat in part 2 was checked against part 1's proposal.
    assert_eq!(report.duplicates.len(), 1, "{report:?}");
    assert_eq!(
        report.duplicates[0].existing_path,
        report.proposed[0].inbox_path
    );
    assert_eq!(fixture.extractor.requests().len(), 2);
}

#[tokio::test]
async fn a_later_conflict_check_marks_the_written_proposal() {
    let fixture = fixture(&[(
        "decisions/standup-day.md",
        active_entry(
            "decision",
            "Team standup day",
            "The team standup happens every Monday at 10:00.\n",
        ),
    )])
    .await;
    let proposal = Proposal::new(
        "decision",
        "Team standup day",
        "The team standup happens every Tuesday at 10:00.",
        ClaimAttribution::StatedByOwner,
    );
    let report = fixture
        .pipeline
        .propose_batch(
            &fixture.target(),
            "alice",
            vec![proposal],
            "Remember standup",
            ConflictCheck::Later,
        )
        .await
        .unwrap();
    // Written at once, without asking the judge.
    assert_eq!(report.proposed.len(), 1, "{report:#?}");
    assert!(report.proposed[0].conflict_check_pending);
    assert!(fixture.judge.requests().is_empty());
    let path = EntryPath::new(&report.proposed[0].inbox_path).unwrap();
    let written = fixture.repository.read(&path).unwrap();
    assert!(written.frontmatter.extra.contains_key("conflict_check"));

    fixture
        .judge
        .push_answer(r#"{"relation": "contradicts", "entry_id": "E1", "reason": "different day"}"#);
    let relation = fixture
        .pipeline
        .check_conflicts(&fixture.target(), &path)
        .await
        .unwrap();
    assert_eq!(
        relation,
        Some(CheckedRelation::Contradicts(
            "decisions/standup-day.md".to_owned()
        ))
    );
    let checked = fixture.repository.read(&path).unwrap();
    assert!(!checked.frontmatter.extra.contains_key("conflict_check"));
    assert!(checked.frontmatter.extra.contains_key("conflicts_with"));
    assert!(fixture.repository.history().unwrap()[0].starts_with("Conflict check for"));
    // Checked once: a second run has nothing to do.
    assert_eq!(
        fixture
            .pipeline
            .check_conflicts(&fixture.target(), &path)
            .await
            .unwrap(),
        None
    );
    assert_eq!(fixture.judge.requests().len(), 1);
}

/// A judge that says when it starts thinking and answers only when released.
struct GatedJudge {
    thinking: Arc<Notify>,
    release: Arc<Notify>,
    answers: Arc<ScriptedChatModel>,
}

impl ChatModel for GatedJudge {
    fn describe(&self) -> String {
        self.answers.describe()
    }

    fn complete<'a>(&'a self, request: &'a ChatRequest) -> LlmFuture<'a, ChatResponse> {
        Box::pin(async move {
            self.thinking.notify_one();
            self.release.notified().await;
            self.answers.complete(request).await
        })
    }
}

#[tokio::test]
async fn the_space_stays_writable_while_the_judge_thinks() {
    let fixture = fixture(&[(
        "decisions/standup-day.md",
        active_entry(
            "decision",
            "Team standup day",
            "The team standup happens every Monday at 10:00.\n",
        ),
    )])
    .await;
    let thinking = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let judge = GatedJudge {
        thinking: thinking.clone(),
        release: release.clone(),
        answers: fixture.judge.clone(),
    };
    let router = ModelRouter::default()
        .with_chat_model(
            LlmTask::Chat,
            Arc::new(ScriptedReaderAndJudge::new(
                fixture.extractor.clone(),
                Arc::new(judge),
            )),
        )
        .with_embedder(Arc::new(HashingEmbedder::new(512)));
    let pipeline = IngestPipeline::new(
        Some(fixture.archive.clone()),
        router,
        fixture.index.clone(),
        IngestSettings {
            duplicate_similarity: mnemosyne_core::Fraction::new(0.97).unwrap(),
            related_similarity: mnemosyne_core::Fraction::new(0.4).unwrap(),
            ..IngestSettings::default()
        },
    );
    let target = fixture.target();
    let remember = |title: &str, body: &str| {
        Proposal::new("decision", title, body, ClaimAttribution::StatedByOwner)
    };
    let report = pipeline
        .propose_batch(
            &target,
            "alice",
            vec![remember(
                "Team standup day",
                "The team standup happens every Tuesday at 10:00.",
            )],
            "Remember standup",
            ConflictCheck::Later,
        )
        .await
        .unwrap();
    let path = EntryPath::new(&report.proposed[0].inbox_path).unwrap();
    fixture
        .judge
        .push_answer(r#"{"relation": "contradicts", "entry_id": "E1", "reason": "different day"}"#);

    let check = pipeline.check_conflicts(&target, &path);
    let write_while_judging = async {
        thinking.notified().await;
        let written = tokio::time::timeout(
            Duration::from_secs(10),
            pipeline.propose_batch(
                &target,
                "alice",
                vec![remember("Lunch place", "The team has lunch at Lavash.")],
                "Remember lunch",
                ConflictCheck::Later,
            ),
        )
        .await
        .expect("a write waited for the judge")
        .unwrap();
        release.notify_one();
        written
    };
    let (relation, written) = tokio::join!(check, write_while_judging);

    assert_eq!(written.proposed.len(), 1, "{written:#?}");
    assert_eq!(
        relation.unwrap(),
        Some(CheckedRelation::Contradicts(
            "decisions/standup-day.md".to_owned()
        ))
    );
    let checked = fixture.repository.read(&path).unwrap();
    assert!(!checked.frontmatter.extra.contains_key("conflict_check"));
    assert!(checked.frontmatter.extra.contains_key("conflicts_with"));
}
