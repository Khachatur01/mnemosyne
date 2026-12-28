use std::collections::BTreeMap;

use mnemosyne_core::{
    ClaimAttribution, EntryTypeCatalog, EntryTypeName, FieldName, LifecycleStatus, Line, seed_types,
};
use mnemosyne_store::{ArchiveRowMode, MemoryStore, NewEntry, StoreError};
use mnemosyne_tables::{
    AlterTableOp, CellValue, ColumnDef, ColumnName, ColumnType, CurrencyCode, QuerySpec, RowStatus,
    TableReviewPolicy, TableSchema, TableSchemaFields, TableSlug, TableStatus,
};
use serde_json::json;

fn catalog() -> EntryTypeCatalog {
    EntryTypeCatalog::new(seed_types())
}

fn col(name: &str, column_type: ColumnType, required: bool) -> ColumnDef {
    ColumnDef {
        name: ColumnName::new(name).unwrap(),
        column_type,
        required,
        deprecated: false,
        default_value: None,
        description: None,
    }
}

async fn create_person(
    store: &MemoryStore,
    title: &str,
    cat: &EntryTypeCatalog,
) -> mnemosyne_core::EntryId {
    store
        .create_entry(
            NewEntry {
                slug: None,
                entry_type: EntryTypeName::new("person").unwrap(),
                title: Line::new(title).unwrap(),
                status: LifecycleStatus::Active,
                sensitive: false,
                attribution: ClaimAttribution::StatedByOwner,
                author: None,
                stale_after: None,
                fields: BTreeMap::new(),
                sources: vec![Line::new("test:m2").unwrap()],
                aliases: Vec::new(),
                body: String::new(),
                recorded_at: None,
                valid_from: None,
            },
            cat,
            None,
        )
        .await
        .unwrap()
        .entry_id
}

async fn create_org(
    store: &MemoryStore,
    title: &str,
    cat: &EntryTypeCatalog,
) -> mnemosyne_core::EntryId {
    store
        .create_entry(
            NewEntry {
                slug: None,
                entry_type: EntryTypeName::new("organization").unwrap(),
                title: Line::new(title).unwrap(),
                status: LifecycleStatus::Active,
                sensitive: false,
                attribution: ClaimAttribution::StatedByOwner,
                author: None,
                stale_after: None,
                fields: BTreeMap::new(),
                sources: vec![Line::new("test:m2").unwrap()],
                aliases: Vec::new(),
                body: String::new(),
                recorded_at: None,
                valid_from: None,
            },
            cat,
            None,
        )
        .await
        .unwrap()
        .entry_id
}

#[tokio::test]
async fn join_renovation_payments_and_budget_sums_by_category() {
    let store = MemoryStore::open_in_memory().await.unwrap();
    store.migrate().await.unwrap();

    let budget_slug = TableSlug::new("renovation-budget").unwrap();
    let payments_slug = TableSlug::new("renovation-payments").unwrap();

    store
        .create_table(
            TableSchema::from_fields(TableSchemaFields {
                slug: budget_slug.clone(),
                title: Line::new("Renovation Budget").unwrap(),
                description: "Planned budget lines".to_owned(),
                sensitive: false,
                review_policy: TableReviewPolicy::PendingReview,
                status: TableStatus::Active,
                columns: vec![
                    col("category", ColumnType::Text, true),
                    col(
                        "budgeted",
                        ColumnType::Money {
                            default_currency: Some(CurrencyCode::new("USD").unwrap()),
                        },
                        true,
                    ),
                ],
            })
            .unwrap(),
        )
        .await
        .unwrap();

    store
        .create_table(
            TableSchema::from_fields(TableSchemaFields {
                slug: payments_slug.clone(),
                title: Line::new("Renovation Payments").unwrap(),
                description: "Actual payments".to_owned(),
                sensitive: false,
                review_policy: TableReviewPolicy::AutoApply,
                status: TableStatus::Active,
                columns: vec![
                    col(
                        "budget_id",
                        ColumnType::RowRef {
                            target_table: budget_slug.clone(),
                        },
                        true,
                    ),
                    col(
                        "amount",
                        ColumnType::Money {
                            default_currency: Some(CurrencyCode::new("USD").unwrap()),
                        },
                        true,
                    ),
                    col("paid_on", ColumnType::Date, true),
                ],
            })
            .unwrap(),
        )
        .await
        .unwrap();

    let electrical = store
        .insert_row(
            &budget_slug,
            BTreeMap::from([
                (ColumnName::new("category").unwrap(), json!("Electrical")),
                (ColumnName::new("budgeted").unwrap(), json!(5000)),
            ]),
            Some("budget-v1"),
        )
        .await
        .unwrap();

    let plumbing = store
        .insert_row(
            &budget_slug,
            BTreeMap::from([
                (ColumnName::new("category").unwrap(), json!("Plumbing")),
                (ColumnName::new("budgeted").unwrap(), json!(3000)),
            ]),
            Some("budget-v1"),
        )
        .await
        .unwrap();

    let p1 = store
        .insert_row(
            &payments_slug,
            BTreeMap::from([
                (
                    ColumnName::new("budget_id").unwrap(),
                    json!(electrical.row_id.as_str()),
                ),
                (
                    ColumnName::new("amount").unwrap(),
                    json!({ "amount": 1200.5, "currency": "USD" }),
                ),
                (ColumnName::new("paid_on").unwrap(), json!("2026-03-01")),
            ]),
            None,
        )
        .await
        .unwrap();

    store
        .insert_row(
            &payments_slug,
            BTreeMap::from([
                (
                    ColumnName::new("budget_id").unwrap(),
                    json!(electrical.row_id.as_str()),
                ),
                (ColumnName::new("amount").unwrap(), json!(800.25)),
                (ColumnName::new("paid_on").unwrap(), json!("2026-03-10")),
            ]),
            None,
        )
        .await
        .unwrap();

    store
        .insert_row(
            &payments_slug,
            BTreeMap::from([
                (
                    ColumnName::new("budget_id").unwrap(),
                    json!(plumbing.row_id.as_str()),
                ),
                (ColumnName::new("amount").unwrap(), json!(950.0)),
                (ColumnName::new("paid_on").unwrap(), json!("2026-03-15")),
            ]),
            None,
        )
        .await
        .unwrap();

    // Hard-deleting `electrical` budget row while `p1` references it must fail unless `force: true`.
    let blocked = store
        .archive_row(&budget_slug, &electrical.row_id, true, false)
        .await;
    assert!(matches!(blocked, Err(StoreError::Conflict(_))));

    let spec: QuerySpec = serde_json::from_value(json!({
        "from": "renovation-payments",
        "joins": [{
            "kind": "inner",
            "table": "renovation-budget",
            "on_left": { "table": "renovation-payments", "column": "budget_id" },
            "on_right": { "table": "renovation-budget", "column": "_row_id" }
        }],
        "group_by": [{ "table": "renovation-budget", "column": "category" }],
        "select": [
            { "agg": "col", "column": { "table": "renovation-budget", "column": "category" } },
            { "agg": "sum", "column": { "table": "renovation-payments", "column": "amount" }, "alias": "total_spent" }
        ],
        "order_by": [{ "target": "total_spent", "direction": "desc" }]
    }))
    .unwrap();

    let result = store.query_tables(spec.clone()).await.unwrap();
    assert_eq!(result.rows.len(), 2);
    assert_eq!(result.rows[0].get("category"), Some(&json!("Electrical")));
    assert_eq!(result.rows[0].get("total_spent"), Some(&json!(2000.75)));
    assert_eq!(result.rows[1].get("category"), Some(&json!("Plumbing")));
    assert_eq!(result.rows[1].get("total_spent"), Some(&json!(950.0)));

    // Soft-archiving payment `p1` excludes it from active queries.
    let archived = store
        .archive_row(&payments_slug, &p1.row_id, false, false)
        .await
        .unwrap();
    assert_eq!(archived.mode, ArchiveRowMode::Archived);

    let after_archive = store.query_tables(spec).await.unwrap();
    assert_eq!(
        after_archive.rows[0].get("category"),
        Some(&json!("Plumbing"))
    );
    assert_eq!(
        after_archive.rows[1].get("category"),
        Some(&json!("Electrical"))
    );
    assert_eq!(
        after_archive.rows[1].get("total_spent"),
        Some(&json!(800.25))
    );
}

#[tokio::test]
async fn salary_history_as_of_date_dossier_and_merge_entities_work_atomically() {
    let store = MemoryStore::open_in_memory().await.unwrap();
    store.migrate().await.unwrap();
    let cat = catalog();

    let aram_dup = create_person(&store, "Aram P.", &cat).await;
    let aram = create_person(&store, "Aram Petrosyan", &cat).await;
    let atg = create_org(&store, "ATG", &cat).await;

    // Give Aram a tracked phone field and a backlinked note.
    store
        .update_entry(
            &aram,
            mnemosyne_store::EntryUpdate {
                fields: BTreeMap::from([(
                    FieldName::new("phone").unwrap(),
                    Some(json!("+374-10-555")),
                )]),
                ..Default::default()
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
                title: Line::new("Compensation review 2025").unwrap(),
                status: LifecycleStatus::Active,
                sensitive: false,
                attribution: ClaimAttribution::StatedByOwner,
                author: None,
                stale_after: None,
                fields: BTreeMap::new(),
                sources: Vec::new(),
                aliases: Vec::new(),
                body: format!("Approved raise for [[{aram}|Aram]]."),
                recorded_at: None,
                valid_from: None,
            },
            &cat,
            None,
        )
        .await
        .unwrap();

    let salary_slug = TableSlug::new("salary-history").unwrap();
    let membership_slug = TableSlug::new("org-memberships").unwrap();

    store
        .create_table(
            TableSchema::from_fields(TableSchemaFields {
                slug: salary_slug.clone(),
                title: Line::new("Salary History").unwrap(),
                description: "Compensation changes".to_owned(),
                sensitive: true,
                review_policy: TableReviewPolicy::PendingReview,
                status: TableStatus::Active,
                columns: vec![
                    col(
                        "person_id",
                        ColumnType::EntityRef {
                            target_types: vec![EntryTypeName::new("person").unwrap()],
                        },
                        true,
                    ),
                    col(
                        "amount",
                        ColumnType::Money {
                            default_currency: Some(CurrencyCode::new("USD").unwrap()),
                        },
                        true,
                    ),
                    col("valid_from", ColumnType::Date, true),
                    col("valid_to", ColumnType::Date, false),
                ],
            })
            .unwrap(),
        )
        .await
        .unwrap();

    store
        .create_table(
            TableSchema::from_fields(TableSchemaFields {
                slug: membership_slug.clone(),
                title: Line::new("Org Memberships").unwrap(),
                description: "Who belongs to which organization".to_owned(),
                sensitive: false,
                review_policy: TableReviewPolicy::PendingReview,
                status: TableStatus::Active,
                columns: vec![
                    col(
                        "person_id",
                        ColumnType::EntityRef {
                            target_types: vec![EntryTypeName::new("person").unwrap()],
                        },
                        true,
                    ),
                    col(
                        "org_id",
                        ColumnType::EntityRef {
                            target_types: vec![EntryTypeName::new("organization").unwrap()],
                        },
                        true,
                    ),
                    col(
                        "mentors",
                        ColumnType::MultiEntityRef {
                            target_types: vec![EntryTypeName::new("person").unwrap()],
                        },
                        false,
                    ),
                    col("role", ColumnType::Text, true),
                ],
            })
            .unwrap(),
        )
        .await
        .unwrap();

    // EntityRef target type enforcement: passing `atg` (organization) as `person_id` must fail.
    let wrong_type = store
        .insert_row(
            &salary_slug,
            BTreeMap::from([
                (ColumnName::new("person_id").unwrap(), json!(atg.as_str())),
                (ColumnName::new("amount").unwrap(), json!(1000)),
                (ColumnName::new("valid_from").unwrap(), json!("2025-01-01")),
            ]),
            None,
        )
        .await;
    assert!(matches!(wrong_type, Err(StoreError::InvalidInput(_))));

    // Two salary intervals: one recorded under `aram_dup` (2025-01-01..2025-09-01), one under `aram` (2025-09-01..NULL).
    let sal_early = store
        .insert_row(
            &salary_slug,
            BTreeMap::from([
                (
                    ColumnName::new("person_id").unwrap(),
                    json!(aram_dup.as_str()),
                ),
                (ColumnName::new("amount").unwrap(), json!(80_000)),
                (ColumnName::new("valid_from").unwrap(), json!("2025-01-01")),
                (ColumnName::new("valid_to").unwrap(), json!("2025-09-01")),
            ]),
            None,
        )
        .await
        .unwrap();

    store
        .insert_row(
            &salary_slug,
            BTreeMap::from([
                (ColumnName::new("person_id").unwrap(), json!(aram.as_str())),
                (ColumnName::new("amount").unwrap(), json!(95_000)),
                (ColumnName::new("valid_from").unwrap(), json!("2025-09-01")),
            ]),
            None,
        )
        .await
        .unwrap();

    let mem_row = store
        .insert_row(
            &membership_slug,
            BTreeMap::from([
                (ColumnName::new("person_id").unwrap(), json!(aram.as_str())),
                (ColumnName::new("org_id").unwrap(), json!(atg.as_str())),
                (
                    ColumnName::new("mentors").unwrap(),
                    json!([aram_dup.as_str()]),
                ),
                (ColumnName::new("role").unwrap(), json!("Co-founder")),
            ]),
            None,
        )
        .await
        .unwrap();

    // Merge `aram_dup` into `aram`: rewrites `sal_early.person_id` and `mem_row.mentors` + `table_refs` atomically!
    let merge_report = store
        .merge_entities(&aram_dup, &aram, None, &cat, None)
        .await
        .unwrap();
    assert_eq!(merge_report.table_rows_rewritten, 2);

    let refreshed_sal = store
        .get_row(&salary_slug, &sal_early.row_id)
        .await
        .unwrap();
    assert_eq!(
        refreshed_sal
            .cells
            .get(&ColumnName::new("person_id").unwrap()),
        Some(&CellValue::EntityRef(aram.clone()))
    );
    let refreshed_mem = store
        .get_row(&membership_slug, &mem_row.row_id)
        .await
        .unwrap();
    assert_eq!(
        refreshed_mem
            .cells
            .get(&ColumnName::new("mentors").unwrap()),
        Some(&CellValue::MultiEntityRef(vec![aram.clone()]))
    );

    // AsOfDate("2025-06-01") returns Aram's historical 80,000 salary.
    let as_of_spec: QuerySpec = serde_json::from_value(json!({
        "from": "salary-history",
        "filters": [
            { "op": "eq", "column": { "column": "person_id" }, "value": aram.as_str() },
            { "op": "as_of_date", "date": "2025-06-01" }
        ]
    }))
    .unwrap();
    let as_of_rows = store.query_tables(as_of_spec).await.unwrap();
    assert_eq!(as_of_rows.rows.len(), 1);
    assert_eq!(
        as_of_rows.rows[0].get("amount"),
        Some(&json!({ "amount": 80_000.0, "currency": "USD" }))
    );

    // Entity dossier for Aram returns note + field history + org-memberships + salary-history.
    let dossier = store.entity_dossier(&aram).await.unwrap();
    assert_eq!(dossier.entry.entry_id, aram);
    assert_eq!(dossier.field_history.len(), 1);
    assert_eq!(dossier.backlinked_notes.len(), 1);
    assert_eq!(dossier.backlinked_notes[0].entry.entry_id, note.entry_id);
    let slice_slugs: Vec<&str> = dossier
        .table_slices
        .iter()
        .map(|s| s.schema.slug.as_str())
        .collect();
    assert_eq!(slice_slugs, vec!["org-memberships", "salary-history"]);
    assert_eq!(dossier.table_slices[0].rows.len(), 1);
    assert_eq!(dossier.table_slices[1].rows.len(), 2);
}

#[tokio::test]
async fn alter_table_supports_add_backfill_rename_deprecate_drop_and_archive() {
    let store = MemoryStore::open_in_memory().await.unwrap();
    store.migrate().await.unwrap();

    let slug = TableSlug::new("gifts").unwrap();
    store
        .create_table(
            TableSchema::from_fields(TableSchemaFields {
                slug: slug.clone(),
                title: Line::new("Gifts").unwrap(),
                description: "Gift ideas".to_owned(),
                sensitive: false,
                review_policy: TableReviewPolicy::PendingReview,
                status: TableStatus::Active,
                columns: vec![
                    col("item", ColumnType::Text, true),
                    col("cost", ColumnType::Integer, false),
                ],
            })
            .unwrap(),
        )
        .await
        .unwrap();

    let row = store
        .insert_row(
            &slug,
            BTreeMap::from([
                (ColumnName::new("item").unwrap(), json!("Espresso cups")),
                (ColumnName::new("cost").unwrap(), json!(45)),
            ]),
            None,
        )
        .await
        .unwrap();

    // Required column without backfill is refused.
    assert!(
        store
            .alter_table(
                &slug,
                vec![AlterTableOp::AddColumn {
                    column: col("occasion", ColumnType::Text, true),
                    backfill: None,
                }]
            )
            .await
            .is_err()
    );

    // Add optional + required with backfill + rename + deprecate.
    store
        .alter_table(
            &slug,
            vec![
                AlterTableOp::AddColumn {
                    column: col("occasion", ColumnType::Text, true),
                    backfill: Some(json!("Birthday")),
                },
                AlterTableOp::RenameColumn {
                    from: ColumnName::new("cost").unwrap(),
                    to: ColumnName::new("price_usd").unwrap(),
                },
                AlterTableOp::DeprecateColumn {
                    column: ColumnName::new("price_usd").unwrap(),
                },
            ],
        )
        .await
        .unwrap();

    let updated = store.get_row(&slug, &row.row_id).await.unwrap();
    assert_eq!(updated.status, RowStatus::Active);
    assert_eq!(
        updated.cells.get(&ColumnName::new("occasion").unwrap()),
        Some(&CellValue::Text("Birthday".to_owned()))
    );
    assert_eq!(
        updated.cells.get(&ColumnName::new("price_usd").unwrap()),
        Some(&CellValue::Integer(45))
    );

    // Drop column without `allow_data_loss: true` is refused.
    assert!(
        store
            .alter_table(
                &slug,
                vec![AlterTableOp::DropColumn {
                    column: ColumnName::new("price_usd").unwrap(),
                    allow_data_loss: false,
                }]
            )
            .await
            .is_err()
    );

    // Drop column with `allow_data_loss: true` succeeds.
    store
        .alter_table(
            &slug,
            vec![AlterTableOp::DropColumn {
                column: ColumnName::new("price_usd").unwrap(),
                allow_data_loss: true,
            }],
        )
        .await
        .unwrap();

    let after_drop = store.get_row(&slug, &row.row_id).await.unwrap();
    assert!(
        !after_drop
            .cells
            .contains_key(&ColumnName::new("price_usd").unwrap())
    );

    let archived_tbl = store.archive_table(&slug).await.unwrap();
    assert_eq!(archived_tbl.schema.status, TableStatus::Archived);
}
