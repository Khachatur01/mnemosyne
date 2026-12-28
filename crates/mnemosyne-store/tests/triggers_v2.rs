use std::collections::{BTreeMap, BTreeSet};

use chrono::{Duration, NaiveTime, TimeZone, Utc};
use mnemosyne_core::{
    ChangeOp, ChangeSet, ChangeSetStatus, ClaimAttribution, ColumnName, DeliveryMode, EntityTarget,
    EntryTypeCatalog, EntryTypeName, Line, LinkedRowTarget, RowTarget, TableSlug, TempRef,
    ThresholdOp, TriggerConditionKind, TriggerState, UndoRecord, seed_types,
};
use mnemosyne_notify::{BriefingScope, NewTrigger, TriggerCondition, TriggerFilter};
use mnemosyne_store::{MemoryStore, NewEntry, StoreError, new_changeset_id};
use mnemosyne_tables::{
    ColumnDef, ColumnOrSystem, ColumnRef, ColumnType, CurrencyCode, QuerySpec, SelectExpr,
    TableReviewPolicy, TableSchema, TableSchemaFields, TableStatus,
};
use serde_json::json;

fn test_catalog() -> EntryTypeCatalog {
    EntryTypeCatalog::new(seed_types())
}

fn vacations_schema() -> TableSchema {
    TableSchema::from_fields(TableSchemaFields {
        slug: TableSlug::new("vacations").unwrap(),
        title: Line::new("Vacations").unwrap(),
        description: "Planned trips".to_owned(),
        sensitive: false,
        review_policy: TableReviewPolicy::AutoApply,
        status: TableStatus::Active,
        columns: vec![
            ColumnDef {
                name: ColumnName::new("person_id").unwrap(),
                column_type: ColumnType::EntityRef {
                    target_types: vec![EntryTypeName::new("person").unwrap()],
                },
                required: true,
                deprecated: false,
                default_value: None,
                description: None,
            },
            ColumnDef {
                name: ColumnName::new("start_date").unwrap(),
                column_type: ColumnType::Date,
                required: true,
                deprecated: false,
                default_value: None,
                description: None,
            },
            ColumnDef {
                name: ColumnName::new("destination").unwrap(),
                column_type: ColumnType::Text,
                required: false,
                deprecated: false,
                default_value: None,
                description: None,
            },
        ],
    })
    .unwrap()
}

fn payments_schema() -> TableSchema {
    TableSchema::from_fields(TableSchemaFields {
        slug: TableSlug::new("renovation-payments").unwrap(),
        title: Line::new("Renovation Payments").unwrap(),
        description: "Payments to contractors".to_owned(),
        sensitive: false,
        review_policy: TableReviewPolicy::AutoApply,
        status: TableStatus::Active,
        columns: vec![
            ColumnDef {
                name: ColumnName::new("vendor").unwrap(),
                column_type: ColumnType::Text,
                required: true,
                deprecated: false,
                default_value: None,
                description: None,
            },
            ColumnDef {
                name: ColumnName::new("amount").unwrap(),
                column_type: ColumnType::Money {
                    default_currency: Some(CurrencyCode::new("USD").unwrap()),
                },
                required: true,
                deprecated: false,
                default_value: None,
                description: None,
            },
        ],
    })
    .unwrap()
}

fn meetings_schema(slug: &str) -> TableSchema {
    TableSchema::from_fields(TableSchemaFields {
        slug: TableSlug::new(slug).unwrap(),
        title: Line::new(slug).unwrap(),
        description: "Interaction log".to_owned(),
        sensitive: false,
        review_policy: TableReviewPolicy::AutoApply,
        status: TableStatus::Active,
        columns: vec![
            ColumnDef {
                name: ColumnName::new("person_id").unwrap(),
                column_type: ColumnType::EntityRef {
                    target_types: vec![EntryTypeName::new("person").unwrap()],
                },
                required: true,
                deprecated: false,
                default_value: None,
                description: None,
            },
            ColumnDef {
                name: ColumnName::new("topic").unwrap(),
                column_type: ColumnType::Text,
                required: true,
                deprecated: false,
                default_value: None,
                description: None,
            },
        ],
    })
    .unwrap()
}

#[tokio::test]
async fn data_date_relative_recomputes_atomically_on_row_update_and_fires_on_new_date() {
    let store = MemoryStore::open_in_memory().await.unwrap();
    store.migrate().await.unwrap();
    let catalog = test_catalog();
    store.create_table(vacations_schema()).await.unwrap();

    let aram = store
        .create_entry(
            NewEntry {
                slug: None,
                entry_type: EntryTypeName::new("person").unwrap(),
                title: Line::new("Aram").unwrap(),
                status: mnemosyne_core::LifecycleStatus::Active,
                sensitive: false,
                attribution: ClaimAttribution::StatedByOwner,
                author: None,
                stale_after: None,
                fields: BTreeMap::new(),
                sources: Vec::new(),
                aliases: Vec::new(),
                body: String::new(),
                recorded_at: None,
                valid_from: None,
            },
            &catalog,
            None,
        )
        .await
        .unwrap();

    let vac_row = store
        .insert_row(
            &TableSlug::new("vacations").unwrap(),
            BTreeMap::from([
                (
                    ColumnName::new("person_id").unwrap(),
                    json!(aram.entry_id.as_str()),
                ),
                (ColumnName::new("start_date").unwrap(), json!("2027-03-10")),
                (ColumnName::new("destination").unwrap(), json!("Rome")),
            ]),
            None,
        )
        .await
        .unwrap();

    let trigger = store
        .create_trigger(NewTrigger {
            title: "Remind Aram trip prep".to_owned(),
            body: Some("Check passport and flights".to_owned()),
            condition: TriggerCondition::DataDateRelative {
                table: TableSlug::new("vacations").unwrap(),
                row_id: vac_row.row_id.clone(),
                date_column: ColumnName::new("start_date").unwrap(),
                offset_days: -2,
                deliver_at_local: NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
                timezone: None,
            },
            delivery_mode: Some(DeliveryMode::Push),
            linked_entities: vec![aram.entry_id.clone()],
            linked_row: None,
            context_entity_id: None,
            channels: BTreeSet::new(),
        })
        .await
        .unwrap();

    assert_eq!(
        trigger.next_eval_at,
        Some(Utc.with_ymd_and_hms(2027, 3, 8, 9, 0, 0).unwrap())
    );

    // Move vacation start_date from 2027-03-10 to 2027-03-20 -> next_eval_at must shift atomically to 2027-03-18.
    store
        .update_row(
            &TableSlug::new("vacations").unwrap(),
            &vac_row.row_id,
            BTreeMap::from([(
                ColumnName::new("start_date").unwrap(),
                Some(json!("2027-03-20")),
            )]),
            None,
        )
        .await
        .unwrap();

    let shifted = store.get_trigger(&trigger.trigger_id).await.unwrap();
    assert_eq!(
        shifted.next_eval_at,
        Some(Utc.with_ymd_and_hms(2027, 3, 18, 9, 0, 0).unwrap())
    );

    // Evaluating at 2027-03-08 (old date) must NOT fire!
    let eval_old = store
        .evaluate_due_triggers(Utc.with_ymd_and_hms(2027, 3, 8, 12, 0, 0).unwrap())
        .await
        .unwrap();
    assert!(eval_old.fired_events.is_empty());

    // Evaluating at 2027-03-18 09:00Z MUST fire!
    let eval_new = store
        .evaluate_due_triggers(Utc.with_ymd_and_hms(2027, 3, 18, 9, 0, 0).unwrap())
        .await
        .unwrap();
    assert_eq!(eval_new.fired_events.len(), 1);
    assert_eq!(eval_new.fired_events[0].trigger_id, trigger.trigger_id);

    let fired_trigger = store.get_trigger(&trigger.trigger_id).await.unwrap();
    assert_eq!(fired_trigger.state, TriggerState::Fired);
    assert_eq!(fired_trigger.next_eval_at, None);
}

#[tokio::test]
async fn data_threshold_stays_silent_below_fires_once_above_and_respects_cooldown() {
    let store = MemoryStore::open_in_memory().await.unwrap();
    store.migrate().await.unwrap();
    store.create_table(payments_schema()).await.unwrap();

    let query = QuerySpec {
        from: TableSlug::new("renovation-payments").unwrap(),
        joins: Vec::new(),
        filters: Vec::new(),
        group_by: Vec::new(),
        select: vec![SelectExpr::Sum {
            column: ColumnRef {
                table: None,
                column: ColumnOrSystem::User(ColumnName::new("amount").unwrap()),
            },
            alias: None,
        }],
        order_by: Vec::new(),
        include_archived: false,
        limit: Default::default(),
        offset: 0,
    };

    let trigger = store
        .create_trigger(NewTrigger {
            title: "Renovation budget exceeded".to_owned(),
            body: Some("Total renovation spending exceeded $500k".to_owned()),
            condition: TriggerCondition::DataThreshold {
                query,
                operator: ThresholdOp::Gt,
                threshold: 500_000.0,
                cooldown_hours: 24,
            },
            delivery_mode: Some(DeliveryMode::Push),
            linked_entities: Vec::new(),
            linked_row: None,
            context_entity_id: None,
            channels: BTreeSet::new(),
        })
        .await
        .unwrap();

    store
        .insert_row(
            &TableSlug::new("renovation-payments").unwrap(),
            BTreeMap::from([
                (ColumnName::new("vendor").unwrap(), json!("Builder Co")),
                (ColumnName::new("amount").unwrap(), json!(400_000)),
            ]),
            None,
        )
        .await
        .unwrap();

    let t0 = Utc.with_ymd_and_hms(2027, 4, 1, 10, 0, 0).unwrap();
    let r1 = store.evaluate_due_triggers(t0).await.unwrap();
    assert!(r1.fired_events.is_empty(), "400k <= 500k must stay silent");

    store
        .insert_row(
            &TableSlug::new("renovation-payments").unwrap(),
            BTreeMap::from([
                (ColumnName::new("vendor").unwrap(), json!("Electrician")),
                (ColumnName::new("amount").unwrap(), json!(150_000)),
            ]),
            None,
        )
        .await
        .unwrap();

    let t1 = t0 + Duration::hours(1);
    let r2 = store.evaluate_due_triggers(t1).await.unwrap();
    assert_eq!(r2.fired_events.len(), 1);
    assert_eq!(r2.fired_events[0].metric_value, Some(550_000.0));

    // Inside cooldown_hours (24h): stays silent.
    let r3 = store
        .evaluate_due_triggers(t1 + Duration::hours(12))
        .await
        .unwrap();
    assert!(r3.fired_events.is_empty());

    // After cooldown_hours (24h): fires again.
    let r4 = store
        .evaluate_due_triggers(t1 + Duration::hours(25))
        .await
        .unwrap();
    assert_eq!(r4.fired_events.len(), 1);
    assert_eq!(r4.fired_events[0].trigger_id, trigger.trigger_id);
}

#[tokio::test]
async fn drift_trigger_respects_check_tables_and_stays_silent_after_activity() {
    let store = MemoryStore::open_in_memory().await.unwrap();
    store.migrate().await.unwrap();
    let catalog = test_catalog();
    store
        .create_table(meetings_schema("meetings"))
        .await
        .unwrap();
    store
        .create_table(meetings_schema("payments"))
        .await
        .unwrap();

    let t0 = Utc.with_ymd_and_hms(2027, 1, 1, 12, 0, 0).unwrap();
    let aram = store
        .create_entry(
            NewEntry {
                slug: None,
                entry_type: EntryTypeName::new("person").unwrap(),
                title: Line::new("Aram").unwrap(),
                status: mnemosyne_core::LifecycleStatus::Active,
                sensitive: false,
                attribution: ClaimAttribution::StatedByOwner,
                author: None,
                stale_after: None,
                fields: BTreeMap::new(),
                sources: Vec::new(),
                aliases: Vec::new(),
                body: String::new(),
                recorded_at: Some(t0),
                valid_from: None,
            },
            &catalog,
            None,
        )
        .await
        .unwrap();

    let drift = store
        .create_trigger(NewTrigger {
            title: "Check in with Aram".to_owned(),
            body: None,
            condition: TriggerCondition::Drift {
                entity_id: aram.entry_id.clone(),
                max_silence_days: 14,
                check_tables: vec![TableSlug::new("meetings").unwrap()],
            },
            delivery_mode: Some(DeliveryMode::Push),
            linked_entities: Vec::new(),
            linked_row: None,
            context_entity_id: None,
            channels: BTreeSet::new(),
        })
        .await
        .unwrap();

    // At day 10 -> silent.
    let eval_10 = store
        .evaluate_due_triggers(t0 + Duration::days(10))
        .await
        .unwrap();
    assert!(eval_10.fired_events.is_empty());

    // Activity in unrelated table `payments` does not reset `check_tables: ["meetings"]`,
    // whereas a note linking to Aram created at t0 + 12 days DOES reset activity!
    let t_note = t0 + Duration::days(12);
    store
        .create_entry(
            NewEntry {
                slug: None,
                entry_type: EntryTypeName::new("event").unwrap(),
                title: Line::new("Coffee with Aram").unwrap(),
                status: mnemosyne_core::LifecycleStatus::Active,
                sensitive: false,
                attribution: ClaimAttribution::StatedByOwner,
                author: None,
                stale_after: None,
                fields: BTreeMap::new(),
                sources: Vec::new(),
                aliases: Vec::new(),
                body: format!("Caught up with [[{}|Aram]].", aram.entry_id),
                recorded_at: Some(t_note),
                valid_from: None,
            },
            &catalog,
            None,
        )
        .await
        .unwrap();

    // Day 20 (only 8 days after note) -> still silent!
    let eval_20 = store
        .evaluate_due_triggers(t0 + Duration::days(20))
        .await
        .unwrap();
    assert!(eval_20.fired_events.is_empty());

    // Day 27 (15 days after note, > 14 days silence) -> fires!
    let eval_27 = store
        .evaluate_due_triggers(t0 + Duration::days(27))
        .await
        .unwrap();
    assert_eq!(eval_27.fired_events.len(), 1);
    assert_eq!(eval_27.fired_events[0].trigger_id, drift.trigger_id);

    // Briefing surfaces the drift warning.
    let briefing = store
        .get_briefing(
            Some(&aram.entry_id),
            BriefingScope::Today,
            t0 + Duration::days(27),
        )
        .await
        .unwrap();
    assert_eq!(briefing.drift_warnings.len(), 1);
    assert_eq!(briefing.drift_warnings[0].entity_id, aram.entry_id);
    assert!(briefing.drift_warnings[0].silence_days >= 15);
}

#[tokio::test]
async fn changeset_create_trigger_resolves_temp_refs_and_reverts_atomically() {
    let store = MemoryStore::open_in_memory().await.unwrap();
    store.migrate().await.unwrap();
    let catalog = test_catalog();
    store.create_table(vacations_schema()).await.unwrap();

    let now = Utc::now();
    let chg_id = new_changeset_id().unwrap();
    let temp_aram = TempRef::new("$new_aram").unwrap();
    let temp_vac = TempRef::new("$new_vac").unwrap();

    let changeset = ChangeSet {
        id: chg_id.clone(),
        status: ChangeSetStatus::PendingReview,
        source_kind: "cli".to_owned(),
        source_reference: "m4-1".to_owned(),
        raw_archive_hash: "a".repeat(64),
        summary: "Add Aram vacation and triggers".to_owned(),
        operations: vec![
            ChangeOp::CreateEntity {
                temp_ref: Some(temp_aram.clone()),
                entry_type: EntryTypeName::new("person").unwrap(),
                title: Line::new("Aram").unwrap(),
                slug: None,
                body: String::new(),
                sensitive: false,
                attribution: ClaimAttribution::StatedByOwner,
                author: None,
                stale_after: None,
                fields: BTreeMap::new(),
                aliases: Vec::new(),
                sources: Vec::new(),
                valid_from: None,
                quotes: vec!["Aram".to_owned()],
            },
            ChangeOp::InsertRow {
                temp_ref: Some(temp_vac.clone()),
                table: TableSlug::new("vacations").unwrap(),
                cells: BTreeMap::from([
                    (ColumnName::new("person_id").unwrap(), json!("$new_aram")),
                    (ColumnName::new("start_date").unwrap(), json!("2027-03-10")),
                ]),
                source: None,
                quotes: vec!["2027-03-10".to_owned()],
            },
            ChangeOp::CreateTrigger {
                title: Line::new("Pack for Aram's trip").unwrap(),
                body: None,
                condition: json!({
                    "kind": "data_date_relative",
                    "table": "vacations",
                    "row_id": "$new_vac",
                    "date_column": "start_date",
                    "offset_days": -2,
                    "deliver_at_local": "09:00:00"
                }),
                delivery_mode: Some(DeliveryMode::Push),
                linked_entities: vec![EntityTarget::Temp(temp_aram.clone())],
                linked_row: Some(LinkedRowTarget {
                    table: TableSlug::new("vacations").unwrap(),
                    row_id: RowTarget::Temp(temp_vac),
                }),
                context_entity: Some(EntityTarget::Temp(temp_aram.clone())),
                quotes: vec!["Aram trip".to_owned()],
            },
            ChangeOp::CreateTrigger {
                title: Line::new("Ask Aram about contractor invoice").unwrap(),
                body: Some("Mention next time we talk".to_owned()),
                condition: json!({
                    "kind": "context",
                    "context_kind": "person",
                    "entity_id": "$new_aram"
                }),
                delivery_mode: None,
                linked_entities: Vec::new(),
                linked_row: None,
                context_entity: None,
                quotes: vec!["Aram".to_owned()],
            },
        ],
        clarifications: Vec::new(),
        undo_log: None,
        created_at: now,
        updated_at: now,
    };

    let applied = store
        .create_and_commit_changeset(changeset, &catalog, &BTreeMap::new())
        .await
        .unwrap();
    assert_eq!(applied.status, ChangeSetStatus::Applied);
    let undo = applied.undo_log.as_ref().unwrap();
    assert_eq!(undo.records.len(), 4);

    let aram_id = match &undo.records[0] {
        UndoRecord::CreatedEntry { after } => after.entry_id.clone(),
        other => panic!("expected CreatedEntry, got {other:?}"),
    };
    let vac_row_id = match &undo.records[1] {
        UndoRecord::InsertedRow { after, .. } => after.row_id.clone(),
        other => panic!("expected InsertedRow, got {other:?}"),
    };
    let date_trg_id = match &undo.records[2] {
        UndoRecord::CreatedTrigger { trigger_id, .. } => trigger_id.clone(),
        other => panic!("expected CreatedTrigger, got {other:?}"),
    };
    let ctx_trg_id = match &undo.records[3] {
        UndoRecord::CreatedTrigger { trigger_id, .. } => trigger_id.clone(),
        other => panic!("expected CreatedTrigger, got {other:?}"),
    };

    let date_trg = store.get_trigger(&date_trg_id).await.unwrap();
    assert_eq!(
        date_trg.next_eval_at,
        Some(Utc.with_ymd_and_hms(2027, 3, 8, 9, 0, 0).unwrap())
    );
    assert_eq!(date_trg.linked_entities, vec![aram_id.clone()]);
    assert_eq!(
        date_trg.linked_row.as_ref().map(|r| r.row_id.clone()),
        Some(vac_row_id.clone())
    );

    let ctx_trg = store.get_trigger(&ctx_trg_id).await.unwrap();
    assert_eq!(ctx_trg.delivery_mode, DeliveryMode::PullOnly);
    assert_eq!(ctx_trg.context_entity_id, Some(aram_id.clone()));

    let listed = store
        .list_triggers(&TriggerFilter {
            state: None,
            condition_kind: Some(TriggerConditionKind::Context),
            context_entity_id: Some(aram_id.clone()),
            limit: 50,
            offset: 0,
        })
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].trigger_id, ctx_trg_id);

    // Revert deletes both triggers, the row, and the entity in one transaction.
    let reverted = store.revert_changeset(&chg_id).await.unwrap();
    assert_eq!(reverted.status, ChangeSetStatus::Reverted);
    assert!(matches!(
        store.get_trigger(&date_trg_id).await,
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        store.get_trigger(&ctx_trg_id).await,
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        store.get_entry(&aram_id).await,
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        store
            .get_row(&TableSlug::new("vacations").unwrap(), &vac_row_id)
            .await,
        Err(StoreError::NotFound(_))
    ));
}
