use chrono::NaiveDate;
use mnemosyne_index::{BoxFuture, IndexStorage, SearchQuery, TextEmbedder, TursoIndex};
use mnemosyne_okf::{Document, Frontmatter};
use mnemosyne_store::{Committer, EntryPath, Vault};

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

fn populate_benchmark_vault(root: &std::path::Path) -> Vault {
    let vault = Vault::init_or_open(&root.join("vault"), Committer::default()).unwrap();

    vault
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

    vault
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
    vault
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
    vault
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

    vault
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

    vault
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
    vault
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
    vault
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
    vault
        .archive(&retired_path, "Archive old tea note")
        .unwrap();

    vault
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

    vault
}

async fn run_benchmark_suite(
    index_path: &std::path::Path,
    vault: &Vault,
    reference_date: NaiveDate,
) -> (
    mnemosyne_index::Watermark,
    Vec<mnemosyne_index::SearchHit>,
    Vec<mnemosyne_index::SearchHit>,
    Vec<mnemosyne_index::SearchHit>,
    Vec<mnemosyne_index::SearchHit>,
    mnemosyne_index::LinkNeighborhood,
) {
    let embedder = TopicEmbedder;
    let index = TursoIndex::open(index_path).await.unwrap();
    index.migrate().await.unwrap();
    let watermark = index.rebuild(vault, Some(&embedder)).await.unwrap();

    // 1. Lexical ranking with status & staleness weighting.
    let coffee_query = SearchQuery::new("morning coffee roast preference", reference_date);
    let coffee_hits = index.search(&coffee_query).await.unwrap();

    // 2. Hybrid/semantic paraphrase query ("dental appointment" -> matches tooth cleaning).
    let mut dental_query = SearchQuery::new("dental appointment", reference_date);
    dental_query.query_embedding = Some(embedder.embed("dental appointment").await.unwrap());
    let dental_hits = index.search(&dental_query).await.unwrap();

    // 3. Structured type filter for commitments.
    let mut commitment_query = SearchQuery::new("", reference_date);
    commitment_query.entry_types = vec!["commitment".to_owned()];
    let commitment_hits = index.search(&commitment_query).await.unwrap();

    // 4. Lexical match across folders.
    let deploy_query = SearchQuery::new("nixos caddy turso", reference_date);
    let deploy_hits = index.search(&deploy_query).await.unwrap();

    // 5. Link graph neighborhood around `people/sam.md`.
    let sam_neighborhood = index
        .neighborhood(&EntryPath::new("people/sam.md").unwrap())
        .await
        .unwrap();

    (
        watermark,
        coffee_hits,
        dental_hits,
        commitment_hits,
        deploy_hits,
        sam_neighborhood,
    )
}

#[tokio::test]
async fn deleting_database_and_rebuilding_yields_identical_benchmark_results() {
    let temp = tempfile::tempdir().unwrap();
    let vault = populate_benchmark_vault(temp.path());
    let db_dir = temp.path().join("db");
    let db_file = db_dir.join("index.turso");
    let reference_date = NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();

    let first_run = run_benchmark_suite(&db_file, &vault, reference_date).await;

    // Verify semantic, ranking, isolation, and graph expectations on the benchmark set.
    let (
        ref watermark,
        ref coffee_hits,
        ref dental_hits,
        ref commitment_hits,
        ref deploy_hits,
        ref sam_neighborhood,
    ) = first_run;

    assert_eq!(watermark.entry_count, 9);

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

    assert_eq!(deploy_hits.len(), 1);
    assert_eq!(deploy_hits[0].path.as_str(), "projects/ephen-deploy.md");

    // Link graph unified `[[people/sam|Sam]]` and `[[people/sam.md#calendar]]` into backlinks.
    assert_eq!(sam_neighborhood.outgoing_targets, ["projects/ephen"]);
    let sources: Vec<EntryPath> = sam_neighborhood
        .incoming
        .iter()
        .map(|link| link.source.clone())
        .collect();
    assert_eq!(
        sources,
        [
            EntryPath::new("commitments/q4-report.md").unwrap(),
            EntryPath::new("events/thursday-clinic.md").unwrap(),
        ]
    );

    // Physically wipe the entire database directory and rebuild from the git repository alone.
    std::fs::remove_dir_all(&db_dir).unwrap();
    assert!(!db_file.exists());

    let rebuilt_run = run_benchmark_suite(&db_file, &vault, reference_date).await;
    assert_eq!(first_run, rebuilt_run);
}

#[tokio::test]
async fn incremental_index_and_remove_keep_results_consistent() {
    let index = TursoIndex::open_in_memory().await.unwrap();
    index.migrate().await.unwrap();

    let today = NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
    let path = EntryPath::new("notes/rust-edition.md").unwrap();
    let document = make_entry(
        "reference",
        "Workspace uses Rust 2024",
        "active",
        None,
        "All crates target Rust edition 2024 with resolver 3.\n",
    );

    index.index_entry(&path, &document, None).await.unwrap();

    let query = SearchQuery::new("rust 2024", today);
    let hits = index.search(&query).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, path);

    index.remove_entry(&path).await.unwrap();
    assert!(index.search(&query).await.unwrap().is_empty());
}

#[tokio::test]
async fn an_index_of_several_spaces_is_replaced_by_the_vault_index() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("index.turso");
    {
        // The tables of migration 1, as an older server left them.
        let database = turso::Builder::new_local(path.to_str().unwrap())
            .build()
            .await
            .unwrap();
        let connection = database.connect().unwrap();
        for statement in [
            "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL)",
            "INSERT INTO schema_migrations VALUES (1, 'then'), (11, 'then')",
            "CREATE TABLE space_watermarks (space_id TEXT PRIMARY KEY, head_revision TEXT NOT NULL, entry_count INTEGER NOT NULL)",
            "INSERT INTO space_watermarks VALUES ('private', 'abc', 3)",
            "CREATE TABLE entries (space_id TEXT NOT NULL, entry_path TEXT NOT NULL, entry_type TEXT NOT NULL, title TEXT, status TEXT NOT NULL, stale_after TEXT, author TEXT, sources_json TEXT NOT NULL, body TEXT NOT NULL, token_count INTEGER NOT NULL, merged_into TEXT, PRIMARY KEY (space_id, entry_path))",
            "CREATE TABLE entry_terms (space_id TEXT NOT NULL, term TEXT NOT NULL, entry_path TEXT NOT NULL, weighted_frequency REAL NOT NULL, PRIMARY KEY (space_id, term, entry_path))",
            "CREATE TABLE entry_links (space_id TEXT NOT NULL, source_path TEXT NOT NULL, raw_target TEXT NOT NULL, normalized_target TEXT NOT NULL, position INTEGER NOT NULL, PRIMARY KEY (space_id, source_path, position))",
            "CREATE TABLE entry_embeddings (space_id TEXT NOT NULL, entry_path TEXT NOT NULL, dimensions INTEGER NOT NULL, vector_le BLOB NOT NULL, PRIMARY KEY (space_id, entry_path))",
        ] {
            connection.execute(statement, ()).await.unwrap();
        }
    }

    let index = TursoIndex::open(&path).await.unwrap();
    index.migrate().await.unwrap();
    assert_eq!(
        index.watermark().await.unwrap(),
        None,
        "the vault is indexed again"
    );
    let entry = EntryPath::new("notes/a.md").unwrap();
    let document = make_entry("reference", "A", "active", None, "Alpha [[notes/b]]\n");
    index.index_entry(&entry, &document, None).await.unwrap();
    let today = NaiveDate::from_ymd_opt(2026, 12, 16).unwrap();
    let hits = index
        .search(&SearchQuery::new("alpha", today))
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(index.backlinks("notes/b").await.unwrap(), [entry]);
    index.migrate().await.unwrap();
    assert_eq!(
        index.graph().await.unwrap().entries.len(),
        1,
        "migrating again keeps the data"
    );
}
