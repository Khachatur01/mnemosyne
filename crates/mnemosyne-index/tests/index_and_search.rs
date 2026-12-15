use chrono::NaiveDate;
use mnemosyne_core::SpaceId;
use mnemosyne_index::{BoxFuture, IndexStorage, SearchQuery, TextEmbedder, TursoIndex};
use mnemosyne_okf::{Document, Frontmatter};
use mnemosyne_store::{Committer, EntryPath, SpaceRepository};

/// Deterministic 4-topic embedder for testing semantic and hybrid search
/// without calling an external model:
///   axis 0: dental / medical / doctor / tooth
///   axis 1: coffee / espresso / roast / drink
///   axis 2: rust / nixos / deployment / server
///   axis 3: report / deadline / deliverable / sam
struct TopicEmbedder;

impl TextEmbedder for TopicEmbedder {
    fn embed<'a>(&'a self, text: &'a str) -> BoxFuture<'a, Vec<f32>> {
        Box::pin(async move { Ok(topic_vector(text)) })
    }
}

fn topic_vector(text: &str) -> Vec<f32> {
    let lower = text.to_lowercase();
    let score_axis = |keywords: &[&str]| -> f32 {
        keywords
            .iter()
            .filter(|&&word| lower.contains(word))
            .count() as f32
    };
    let mut vector = vec![
        score_axis(&["dental", "dentist", "tooth", "teeth", "patel", "clinic"]),
        score_axis(&["coffee", "espresso", "roast", "caffeine", "brew"]),
        score_axis(&["rust", "nixos", "caddy", "turso", "server", "deploy"]),
        score_axis(&["report", "quarterly", "deliverable", "promise", "sam"]),
    ];
    // Ensure every document gets a small baseline component so vectors are non-zero.
    if vector.iter().all(|&component| component == 0.0) {
        vector[2] = 0.05;
    }
    vector
}

fn make_entry(
    entry_type: &str,
    title: &str,
    status: &str,
    stale_after: Option<NaiveDate>,
    body: &str,
) -> Document {
    let mut frontmatter = Frontmatter::new(entry_type);
    frontmatter.title = Some(title.to_owned());
    frontmatter.status = Some(status.to_owned());
    frontmatter.stale_after = stale_after;
    Document::new(frontmatter, body)
}

fn populate_benchmark_spaces(
    root: &std::path::Path,
) -> (SpaceId, SpaceRepository, SpaceId, SpaceRepository) {
    let private_id = SpaceId::new("private").unwrap();
    let team_id = SpaceId::new("team").unwrap();

    let private_repo =
        SpaceRepository::init_or_open(&root.join("private-repo"), Committer::default()).unwrap();
    let team_repo =
        SpaceRepository::init_or_open(&root.join("team-repo"), Committer::default()).unwrap();

    private_repo
        .write(
            &EntryPath::new("people/sam.md").unwrap(),
            &make_entry(
                "person",
                "Sam Karapetyan",
                "active",
                None,
                "Engineering collaborator on [[projects/ephen]].\n",
            ),
            "Add Sam",
        )
        .unwrap();

    private_repo
        .write(
            &EntryPath::new("commitments/q4-report.md").unwrap(),
            &make_entry(
                "commitment",
                "Send quarterly report to Sam",
                "active",
                NaiveDate::from_ymd_opt(2027, 1, 15),
                "Promised [[people/sam|Sam]] the quarterly deliverable summary.\n",
            ),
            "Add quarterly report commitment",
        )
        .unwrap();

    // Paraphrase target: mentions tooth/clinic/Patel, never the word "dentist" or "dental".
    private_repo
        .write(
            &EntryPath::new("events/thursday-clinic.md").unwrap(),
            &make_entry(
                "event",
                "Thursday morning tooth cleaning",
                "active",
                NaiveDate::from_ymd_opt(2027, 2, 1),
                "Visit Dr. Patel at the clinic at 09:30; confirmed with [[people/sam.md#calendar]].\n",
            ),
            "Add clinic event",
        )
        .unwrap();

    // Ranking triad: fresh active vs contested vs overdue stale_after on identical topic.
    private_repo
        .write(
            &EntryPath::new("preferences/coffee-active.md").unwrap(),
            &make_entry(
                "preference",
                "Morning coffee roast preference",
                "active",
                NaiveDate::from_ymd_opt(2027, 6, 1),
                "Prefers Ethiopian light roast filter coffee every morning.\n",
            ),
            "Add active coffee preference",
        )
        .unwrap();

    private_repo
        .write(
            &EntryPath::new("preferences/coffee-contested.md").unwrap(),
            &make_entry(
                "preference",
                "Morning coffee roast preference",
                "contested",
                NaiveDate::from_ymd_opt(2027, 6, 1),
                "Prefers Italian dark roast filter coffee every morning.\n",
            ),
            "Add contested coffee preference",
        )
        .unwrap();

    private_repo
        .write(
            &EntryPath::new("preferences/coffee-overdue.md").unwrap(),
            &make_entry(
                "preference",
                "Morning coffee roast preference",
                "active",
                NaiveDate::from_ymd_opt(2026, 6, 1),
                "Prefers Colombian medium roast filter coffee every morning.\n",
            ),
            "Add overdue coffee preference",
        )
        .unwrap();

    // Inbox and archived entries (must stay hidden unless explicitly requested).
    private_repo
        .write(
            &EntryPath::new("inbox/unreviewed-coffee.md").unwrap(),
            &make_entry(
                "preference",
                "Unreviewed coffee claim",
                "inbox",
                None,
                "Maybe switched to decaf coffee every morning.\n",
            ),
            "Add inbox item",
        )
        .unwrap();

    let retired_path = EntryPath::new("preferences/old-tea.md").unwrap();
    private_repo
        .write(
            &retired_path,
            &make_entry(
                "preference",
                "Old coffee substitute",
                "active",
                None,
                "Used to drink green tea instead of coffee.\n",
            ),
            "Add old tea note",
        )
        .unwrap();
    private_repo
        .archive(&retired_path, "Archive old tea note")
        .unwrap();

    // Separate space entry that must never leak into private-only queries.
    team_repo
        .write(
            &EntryPath::new("projects/ephen-deploy.md").unwrap(),
            &make_entry(
                "decision",
                "Deploy services behind Caddy on NixOS",
                "active",
                None,
                "Every Rust service ships a flake module and runs behind Caddy with Turso.\n",
            ),
            "Add deployment decision",
        )
        .unwrap();

    (private_id, private_repo, team_id, team_repo)
}

async fn run_benchmark_suite(
    index_path: &std::path::Path,
    private_space: &SpaceId,
    private_repo: &SpaceRepository,
    team_space: &SpaceId,
    team_repo: &SpaceRepository,
    reference_date: NaiveDate,
) -> (
    mnemosyne_index::SpaceWatermark,
    mnemosyne_index::SpaceWatermark,
    Vec<mnemosyne_index::SearchHit>,
    Vec<mnemosyne_index::SearchHit>,
    Vec<mnemosyne_index::SearchHit>,
    Vec<mnemosyne_index::SearchHit>,
    Vec<mnemosyne_index::SearchHit>,
    mnemosyne_index::LinkNeighborhood,
) {
    let embedder = TopicEmbedder;
    let index = TursoIndex::open(index_path).await.unwrap();
    index.migrate().await.unwrap();
    let private_watermark = index
        .rebuild_space(private_space, private_repo, Some(&embedder))
        .await
        .unwrap();
    let team_watermark = index
        .rebuild_space(team_space, team_repo, Some(&embedder))
        .await
        .unwrap();

    // 1. Lexical ranking with status & staleness weighting.
    let coffee_query = SearchQuery::new(
        vec![private_space.clone()],
        "morning coffee roast preference",
        reference_date,
    );
    let coffee_hits = index.search(&coffee_query).await.unwrap();

    // 2. Hybrid/semantic paraphrase query ("dental appointment" -> matches tooth cleaning).
    let mut dental_query = SearchQuery::new(
        vec![private_space.clone()],
        "dental appointment",
        reference_date,
    );
    dental_query.query_embedding = Some(embedder.embed("dental appointment").await.unwrap());
    let dental_hits = index.search(&dental_query).await.unwrap();

    // 3. Structured type filter for commitments.
    let mut commitment_query = SearchQuery::new(vec![private_space.clone()], "", reference_date);
    commitment_query.entry_types = vec!["commitment".to_owned()];
    let commitment_hits = index.search(&commitment_query).await.unwrap();

    // 4. Multi-space vs single-space isolation check.
    let private_only_deploy = SearchQuery::new(
        vec![private_space.clone()],
        "nixos caddy turso",
        reference_date,
    );
    let private_deploy_hits = index.search(&private_only_deploy).await.unwrap();

    let both_spaces_deploy = SearchQuery::new(
        vec![private_space.clone(), team_space.clone()],
        "nixos caddy turso",
        reference_date,
    );
    let shared_deploy_hits = index.search(&both_spaces_deploy).await.unwrap();

    // 5. Link graph neighborhood around `people/sam.md`.
    let sam_neighborhood = index
        .neighborhood(private_space, &EntryPath::new("people/sam.md").unwrap())
        .await
        .unwrap();

    (
        private_watermark,
        team_watermark,
        coffee_hits,
        dental_hits,
        commitment_hits,
        private_deploy_hits,
        shared_deploy_hits,
        sam_neighborhood,
    )
}

#[tokio::test]
async fn deleting_database_and_rebuilding_yields_identical_benchmark_results() {
    let temp = tempfile::tempdir().unwrap();
    let (private_id, private_repo, team_id, team_repo) = populate_benchmark_spaces(temp.path());
    let db_dir = temp.path().join("db");
    let db_file = db_dir.join("index.turso");
    let reference_date = NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();

    let first_run = run_benchmark_suite(
        &db_file,
        &private_id,
        &private_repo,
        &team_id,
        &team_repo,
        reference_date,
    )
    .await;

    // Verify semantic, ranking, isolation, and graph expectations on the benchmark set.
    let (
        ref watermark_private,
        _,
        ref coffee_hits,
        ref dental_hits,
        ref commitment_hits,
        ref private_deploy_hits,
        ref shared_deploy_hits,
        ref sam_neighborhood,
    ) = first_run;

    assert_eq!(watermark_private.entry_count, 8);

    // Inbox and archived coffee entries were filtered out; the three coffee preferences
    // outrank the tangential "Thursday morning" match in order: active > contested > overdue.
    let coffee_paths: Vec<&str> = coffee_hits.iter().map(|hit| hit.path.as_str()).collect();
    assert_eq!(
        coffee_paths,
        [
            "preferences/coffee-active.md",
            "preferences/coffee-contested.md",
            "preferences/coffee-overdue.md",
            "events/thursday-clinic.md",
        ]
    );

    // Semantic vector match found `events/thursday-clinic.md` despite zero keyword overlap!
    assert_eq!(dental_hits[0].path.as_str(), "events/thursday-clinic.md");

    // Commitment filter returned solely the commitment entry.
    assert_eq!(commitment_hits.len(), 1);
    assert_eq!(commitment_hits[0].path.as_str(), "commitments/q4-report.md");

    // Space ACL isolation: `team` entry never leaks when querying `private` only.
    assert!(private_deploy_hits.is_empty());
    assert_eq!(shared_deploy_hits.len(), 1);
    assert_eq!(shared_deploy_hits[0].space_id, team_id);

    // Link graph unified `[[people/sam|Sam]]` and `[[people/sam.md#calendar]]` into backlinks.
    assert_eq!(sam_neighborhood.outgoing_targets, ["projects/ephen"]);
    assert_eq!(
        sam_neighborhood.backlink_sources,
        [
            EntryPath::new("commitments/q4-report.md").unwrap(),
            EntryPath::new("events/thursday-clinic.md").unwrap(),
        ]
    );

    // Physically wipe the entire database directory and rebuild from git repositories alone.
    std::fs::remove_dir_all(&db_dir).unwrap();
    assert!(!db_file.exists());

    let rebuilt_run = run_benchmark_suite(
        &db_file,
        &private_id,
        &private_repo,
        &team_id,
        &team_repo,
        reference_date,
    )
    .await;
    assert_eq!(first_run, rebuilt_run);
}

#[tokio::test]
async fn incremental_index_and_remove_keep_results_consistent() {
    let index = TursoIndex::open_in_memory().await.unwrap();
    index.migrate().await.unwrap();

    let space = SpaceId::new("personal").unwrap();
    let today = NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
    let path = EntryPath::new("notes/rust-edition.md").unwrap();
    let document = make_entry(
        "reference",
        "Workspace uses Rust 2024",
        "active",
        None,
        "All crates target Rust edition 2024 with resolver 3.\n",
    );

    index
        .index_entry(&space, &path, &document, None)
        .await
        .unwrap();

    // Empty allowed_spaces must fail closed.
    let unauthorized = SearchQuery::new(Vec::new(), "rust 2024", today);
    assert!(index.search(&unauthorized).await.unwrap().is_empty());

    let authorized = SearchQuery::new(vec![space.clone()], "rust 2024", today);
    let hits = index.search(&authorized).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, path);

    index.remove_entry(&space, &path).await.unwrap();
    assert!(index.search(&authorized).await.unwrap().is_empty());
}
