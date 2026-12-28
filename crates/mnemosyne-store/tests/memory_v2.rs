use std::collections::BTreeMap;

use chrono::NaiveDate;
use mnemosyne_core::{
    ClaimAttribution, EntityAlias, EntrySlug, EntryTypeCatalog, EntryTypeName, FieldName,
    LifecycleStatus, Line, seed_types,
};
use mnemosyne_store::{
    EntryUpdate, FieldPatch, GraphQueryOptions, MemoryStore, NewEntry, ResolveEntityOutcome,
    SearchQuery,
};
use serde_json::json;

fn catalog() -> EntryTypeCatalog {
    EntryTypeCatalog::new(seed_types())
}

fn new_person(
    title: &str,
    aliases: &[&str],
    fields: BTreeMap<FieldName, serde_json::Value>,
) -> NewEntry {
    NewEntry {
        slug: None,
        entry_type: EntryTypeName::new("person").unwrap(),
        title: Line::new(title).unwrap(),
        status: LifecycleStatus::Active,
        sensitive: false,
        attribution: ClaimAttribution::StatedByOwner,
        author: None,
        stale_after: None,
        fields,
        sources: vec![Line::new("test:m1").unwrap()],
        aliases: aliases
            .iter()
            .map(|raw| EntityAlias::new(raw).unwrap())
            .collect(),
        body: String::new(),
        recorded_at: None,
        valid_from: None,
    }
}

#[tokio::test]
async fn two_arams_disambiguate_cleanly() {
    let store = MemoryStore::open_in_memory().await.unwrap();
    store.migrate().await.unwrap();
    let cat = catalog();

    let aram_atg = store
        .create_entry(
            NewEntry {
                body: "Co-founder at ATG.".to_owned(),
                ..new_person(
                    "Aram",
                    &["Aram (ATG)"],
                    BTreeMap::from([(FieldName::new("org").unwrap(), json!("ATG"))]),
                )
            },
            &cat,
            None,
        )
        .await
        .unwrap();

    let aram_electrician = store
        .create_entry(
            NewEntry {
                body: "Licensed residential electrician.".to_owned(),
                ..new_person(
                    "Aram",
                    &["Aram (Electrician)"],
                    BTreeMap::from([(FieldName::new("role").unwrap(), json!("Electrician"))]),
                )
            },
            &cat,
            None,
        )
        .await
        .unwrap();

    let person_type = EntryTypeName::new("person").unwrap();
    match store
        .resolve_entity("Aram", Some(&person_type))
        .await
        .unwrap()
    {
        ResolveEntityOutcome::Ambiguous { candidates } => {
            assert_eq!(candidates.len(), 2);
        }
        other => panic!("expected Ambiguous, got {other:?}"),
    }

    match store
        .resolve_entity("Aram ATG", Some(&person_type))
        .await
        .unwrap()
    {
        ResolveEntityOutcome::Exact { entity } => {
            assert_eq!(entity.entry_id, aram_atg.entry_id);
        }
        other => panic!("expected Exact for Aram ATG, got {other:?}"),
    }

    match store
        .resolve_entity("Aram Electrician", None)
        .await
        .unwrap()
    {
        ResolveEntityOutcome::Exact { entity } => {
            assert_eq!(entity.entry_id, aram_electrician.entry_id);
        }
        other => panic!("expected Exact for Aram Electrician, got {other:?}"),
    }

    assert_eq!(
        store.resolve_entity("Nobody Known", None).await.unwrap(),
        ResolveEntityOutcome::NotFound
    );
}

#[tokio::test]
async fn arbitrary_fields_json_round_trips_and_updates_without_schema_changes() {
    let store = MemoryStore::open_in_memory().await.unwrap();
    store.migrate().await.unwrap();
    let cat = catalog();

    let created = store
        .create_entry(
            NewEntry {
                slug: Some(EntrySlug::new("decisions/use-turso").unwrap()),
                entry_type: EntryTypeName::new("decision").unwrap(),
                title: Line::new("Use Turso as canonical store").unwrap(),
                status: LifecycleStatus::Active,
                sensitive: false,
                attribution: ClaimAttribution::StatedByOwner,
                author: Some(Line::new("owner").unwrap()),
                stale_after: NaiveDate::from_ymd_opt(2027, 6, 1),
                fields: BTreeMap::from([
                    (FieldName::new("confidence").unwrap(), json!(0.95)),
                    (
                        FieldName::new("stakeholders").unwrap(),
                        json!(["Alice", "Bob"]),
                    ),
                    (
                        FieldName::new("custom_meta").unwrap(),
                        json!({ "nested": true, "priority": 1 }),
                    ),
                ]),
                sources: vec![Line::new("adr:001").unwrap()],
                aliases: Vec::new(),
                body: "Single SQLite ACID store.".to_owned(),
                recorded_at: None,
                valid_from: None,
            },
            &cat,
            None,
        )
        .await
        .unwrap();

    assert_eq!(created.fields.get("confidence"), Some(&json!(0.95)));
    assert_eq!(
        created.fields.get("custom_meta"),
        Some(&json!({ "nested": true, "priority": 1 }))
    );

    // Add a new field and remove an existing one.
    let updated = store
        .update_entry(
            &created.entry_id,
            EntryUpdate {
                fields: BTreeMap::from([
                    (FieldName::new("confidence").unwrap(), None),
                    (
                        FieldName::new("reviewed_on").unwrap(),
                        Some(json!("2026-12-28")),
                    ),
                ]),
                ..Default::default()
            },
            &cat,
            None,
        )
        .await
        .unwrap();

    assert!(!updated.fields.contains_key("confidence"));
    assert_eq!(
        updated.fields.get("reviewed_on"),
        Some(&json!("2026-12-28"))
    );
    assert_eq!(
        updated.fields.get("stakeholders"),
        Some(&json!(["Alice", "Bob"]))
    );
    let fetched = store.get_entry(&created.entry_id).await.unwrap();
    assert_eq!(fetched, updated);
}

#[tokio::test]
async fn tracked_field_history_and_as_of_queries() {
    let store = MemoryStore::open_in_memory().await.unwrap();
    store.migrate().await.unwrap();
    let cat = catalog();

    let d1 = NaiveDate::from_ymd_opt(2026, 1, 10).unwrap();
    let d2 = NaiveDate::from_ymd_opt(2026, 5, 15).unwrap();
    let d3 = NaiveDate::from_ymd_opt(2026, 9, 20).unwrap();

    let phone_field = FieldName::new("phone").unwrap();
    let created = store
        .create_entry(
            NewEntry {
                valid_from: Some(d1),
                ..new_person(
                    "Sam Petrosyan",
                    &[],
                    BTreeMap::from([(phone_field.clone(), json!("+374 10 111111"))]),
                )
            },
            &cat,
            None,
        )
        .await
        .unwrap();

    store
        .update_entry(
            &created.entry_id,
            EntryUpdate {
                fields: BTreeMap::from([(phone_field.clone(), Some(json!("+374 10 222222")))]),
                valid_from: Some(d2),
                ..Default::default()
            },
            &cat,
            None,
        )
        .await
        .unwrap();

    store
        .update_entry(
            &created.entry_id,
            EntryUpdate {
                fields: BTreeMap::from([(phone_field.clone(), Some(json!("+374 10 333333")))]),
                valid_from: Some(d3),
                ..Default::default()
            },
            &cat,
            None,
        )
        .await
        .unwrap();

    let all_history = store
        .entity_history(&created.entry_id, Some(&phone_field), None)
        .await
        .unwrap();
    assert_eq!(all_history.len(), 3);
    assert_eq!(all_history[0].valid_to, Some(d2));
    assert_eq!(all_history[1].valid_to, Some(d3));
    assert_eq!(all_history[2].valid_to, None);

    let as_of_feb = store
        .entity_history(
            &created.entry_id,
            Some(&phone_field),
            NaiveDate::from_ymd_opt(2026, 2, 1),
        )
        .await
        .unwrap();
    assert_eq!(as_of_feb.len(), 1);
    assert_eq!(as_of_feb[0].value, json!("+374 10 111111"));

    let as_of_may = store
        .entity_history(&created.entry_id, Some(&phone_field), Some(d2))
        .await
        .unwrap();
    assert_eq!(as_of_may.len(), 1);
    assert_eq!(as_of_may[0].value, json!("+374 10 222222"));

    let as_of_oct = store
        .entity_history(
            &created.entry_id,
            Some(&phone_field),
            NaiveDate::from_ymd_opt(2026, 10, 1),
        )
        .await
        .unwrap();
    assert_eq!(as_of_oct.len(), 1);
    assert_eq!(as_of_oct[0].value, json!("+374 10 333333"));
}

#[tokio::test]
async fn merge_entities_rewrites_links_bodies_aliases_and_fields_atomically() {
    let store = MemoryStore::open_in_memory().await.unwrap();
    store.migrate().await.unwrap();
    let cat = catalog();

    let source = store
        .create_entry(
            NewEntry {
                body: "Met at coffee shop.".to_owned(),
                ..new_person(
                    "A. Petrosyan",
                    &["Aram P."],
                    BTreeMap::from([
                        (FieldName::new("phone").unwrap(), json!("+374 10 111")),
                        (FieldName::new("telegram").unwrap(), json!("@aramp")),
                    ]),
                )
            },
            &cat,
            None,
        )
        .await
        .unwrap();

    let target = store
        .create_entry(
            NewEntry {
                body: "Co-founder at ATG.".to_owned(),
                ..new_person(
                    "Aram Petrosyan",
                    &["Aram (ATG)"],
                    BTreeMap::from([(FieldName::new("phone").unwrap(), json!("+374 10 999"))]),
                )
            },
            &cat,
            None,
        )
        .await
        .unwrap();

    let note = store
        .create_entry(
            NewEntry {
                slug: None,
                entry_type: EntryTypeName::new("decision").unwrap(),
                title: Line::new("Pitch deck owner").unwrap(),
                status: LifecycleStatus::Active,
                sensitive: false,
                attribution: ClaimAttribution::StatedByOwner,
                author: None,
                stale_after: None,
                fields: BTreeMap::new(),
                sources: Vec::new(),
                aliases: Vec::new(),
                body: format!(
                    "[[{}|A. Petrosyan]] owns the deck. Keep `[[{}]]` in code untouched.",
                    source.entry_id, source.entry_id
                ),
                recorded_at: None,
                valid_from: None,
            },
            &cat,
            None,
        )
        .await
        .unwrap();

    let report = store
        .merge_entities(&source.entry_id, &target.entry_id, None, &cat, None)
        .await
        .unwrap();

    assert_eq!(report.updated_entries, vec![note.entry_id.clone()]);
    assert_eq!(report.links_rewritten, 1);

    // Target keeps its own phone and inherits source's telegram + aliases + source.title.
    assert_eq!(
        report.target.fields.get("phone"),
        Some(&json!("+374 10 999"))
    );
    assert_eq!(report.target.fields.get("telegram"), Some(&json!("@aramp")));
    assert!(report.target.aliases.contains(&"a. petrosyan".to_owned()));
    assert!(report.target.aliases.contains(&"aram p.".to_owned()));
    assert!(report.target.aliases.contains(&"aram (atg)".to_owned()));

    // Differing source phone is preserved in target's history.
    let phone_hist = store
        .entity_history(
            &target.entry_id,
            Some(&FieldName::new("phone").unwrap()),
            None,
        )
        .await
        .unwrap();
    assert!(
        phone_hist
            .iter()
            .any(|rec| rec.value == json!("+374 10 111"))
    );

    // Note body & entry_links rewritten to target_id, code block untouched.
    let updated_note = store.get_entry(&note.entry_id).await.unwrap();
    assert!(
        updated_note
            .body
            .contains(&format!("[[{}|A. Petrosyan]]", target.entry_id))
    );
    assert!(
        updated_note
            .body
            .contains(&format!("`[[{}]]`", source.entry_id))
    );

    let graph = store.graph(GraphQueryOptions::default()).await.unwrap();
    assert!(!graph.nodes.iter().any(|n| n.id == source.entry_id.as_str()));
    assert!(
        graph
            .edges
            .iter()
            .any(|e| e.source == note.entry_id.as_str() && e.target == target.entry_id.as_str())
    );

    // Resolving old name now finds target cleanly.
    match store.resolve_entity("A. Petrosyan", None).await.unwrap() {
        ResolveEntityOutcome::Exact { entity } => assert_eq!(entity.entry_id, target.entry_id),
        other => panic!("expected Exact target, got {other:?}"),
    }

    // Source is archived with merged_into = target_id.
    let archived_source = store.get_entry(&source.entry_id).await.unwrap();
    assert_eq!(archived_source.status, LifecycleStatus::Archived);
    assert_eq!(archived_source.merged_into, Some(target.entry_id));
}

#[tokio::test]
async fn hybrid_search_and_hard_forget_work_on_memory_turso() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("memory.turso");
    let store = MemoryStore::open(&db_path).await.unwrap();
    store.migrate().await.unwrap();
    let cat = catalog();

    let vec_a = vec![1.0_f32, 0.0, 0.0];
    let vec_b = vec![0.0_f32, 1.0, 0.0];

    let entry_a = store
        .create_entry(
            NewEntry {
                slug: Some(EntrySlug::new("projects/turso-migration").unwrap()),
                entry_type: EntryTypeName::new("project").unwrap(),
                title: Line::new("Turso canonical migration").unwrap(),
                status: LifecycleStatus::Active,
                sensitive: false,
                attribution: ClaimAttribution::StatedByOwner,
                author: None,
                stale_after: None,
                fields: BTreeMap::new(),
                sources: Vec::new(),
                aliases: Vec::new(),
                body: "Consolidate storage into Turso SQLite.".to_owned(),
                recorded_at: None,
                valid_from: None,
            },
            &cat,
            Some(&vec_a),
        )
        .await
        .unwrap();

    let entry_b = store
        .create_entry(
            NewEntry {
                slug: None,
                entry_type: EntryTypeName::new("preference").unwrap(),
                title: Line::new("Morning espresso").unwrap(),
                status: LifecycleStatus::Active,
                sensitive: false,
                attribution: ClaimAttribution::StatedByOwner,
                author: None,
                stale_after: None,
                fields: BTreeMap::new(),
                sources: Vec::new(),
                aliases: Vec::new(),
                body: "Double shot before coding.".to_owned(),
                recorded_at: None,
                valid_from: None,
            },
            &cat,
            Some(&vec_b),
        )
        .await
        .unwrap();

    let mut query = SearchQuery::new(
        "Turso SQLite",
        NaiveDate::from_ymd_opt(2026, 12, 28).unwrap(),
    );
    query.query_embedding = Some(vec_a.clone());
    let hits = store.search(&query).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].entry_id, entry_a.entry_id);

    // Clear slug and archive then hard-forget.
    let cleared = store
        .update_entry(
            &entry_a.entry_id,
            EntryUpdate {
                slug: Some(FieldPatch::Clear),
                ..Default::default()
            },
            &cat,
            Some(&vec_a),
        )
        .await
        .unwrap();
    assert!(cleared.slug.is_none());

    store.hard_forget_entry(&entry_b.entry_id).await.unwrap();
    assert!(store.get_entry(&entry_b.entry_id).await.is_err());
}
