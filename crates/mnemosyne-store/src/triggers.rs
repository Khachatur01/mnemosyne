use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, NaiveDate, NaiveTime, SecondsFormat, Utc};
use chrono_tz::Tz;
use mnemosyne_core::{
    DeliveryMode, EntryId, EntrySlug, LifecycleStatus, LinkedRowRef, RowId, TriggerId, TriggerState,
};
use mnemosyne_notify::{
    AttemptStatus, AttentionEvent, AttentionEventRecord, BriefingReport, BriefingScope,
    CronSchedule, DriftWarning, NewTrigger, NotificationPreference, PreferenceSource,
    StaleEntrySummary, StoredPreference, Trigger, TriggerCondition, TriggerDeliveryAttempt,
    TriggerFilter, compute_data_date_relative_eval_at, compute_initial_next_eval_at,
    deterministic_attention_event_id, latest_ready_deadline_slot, local_to_utc,
    next_deadline_slot_after, parse_timezone,
};
use mnemosyne_tables::{
    CellValue, ColumnType, ProjectedValueKind, QuerySpec, RowStatus, SelectExpr, TableCatalog,
    TableRow, TableSlug, TableStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use turso::{Connection, Row, Value};

use crate::error::StoreError;
use crate::memory::{MemoryStore, optional_text, truncate_to_seconds};
use crate::model::TriggerPatternStats;
use crate::tables::parse_rfc3339_utc;

/// Generates a new canonical `trg_<26-char-ulid>` identifier.
pub fn new_trigger_id() -> Result<TriggerId, StoreError> {
    let timestamp_ms = Utc::now().timestamp_millis().max(0) as u64;
    let mut random = [0u8; 10];
    getrandom::fill(&mut random).map_err(|error| StoreError::Random(error.to_string()))?;
    Ok(TriggerId::from_parts(timestamp_ms, random))
}

fn new_attention_event_id() -> Result<String, StoreError> {
    let timestamp_ms = Utc::now().timestamp_millis().max(0) as u64;
    let mut random = [0u8; 10];
    getrandom::fill(&mut random).map_err(|error| StoreError::Random(error.to_string()))?;
    let ulid = mnemosyne_core::encode_ulid_26(timestamp_ms, random);
    Ok(format!("att_{ulid}"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredOwnerPreference {
    preference: NotificationPreference,
    source: PreferenceSource,
}

#[derive(Debug, Clone, Default)]
pub struct TriggerEvaluationReport {
    pub fired_events: Vec<AttentionEvent>,
    pub next_wake: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct PendingPushDelivery {
    pub event: AttentionEvent,
    pub channel_name: String,
    pub attempts: u32,
}

#[derive(Debug, Clone)]
pub struct PendingDigestBatch {
    pub channel_name: String,
    pub items: Vec<(AttentionEvent, u32)>,
}

#[derive(Debug, Clone, Default)]
pub struct PendingTriggerDeliveries {
    pub push_items: Vec<PendingPushDelivery>,
    pub digest_batches: Vec<PendingDigestBatch>,
    pub digest_next_wake: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
pub struct NewDeliveryAttempt {
    pub event_id: String,
    pub channel_name: String,
    pub status: AttemptStatus,
    pub error_message: Option<String>,
    pub attempted_at: DateTime<Utc>,
}

impl MemoryStore {
    // -----------------------------------------------------------------------
    // Owner Preference in memory.turso
    // -----------------------------------------------------------------------

    pub async fn seed_owner_preference(
        &self,
        preference: &NotificationPreference,
    ) -> Result<(), StoreError> {
        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            if let Some(existing) = Self::get_owner_preference_locked(&connection).await?
                && existing.source == PreferenceSource::User
            {
                return Ok(());
            }
            Self::write_owner_preference_locked(&connection, preference, PreferenceSource::Config)
                .await
        })
        .await
    }

    pub async fn set_owner_preference(
        &self,
        preference: &NotificationPreference,
    ) -> Result<(), StoreError> {
        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            Self::write_owner_preference_locked(&connection, preference, PreferenceSource::User)
                .await
        })
        .await
    }

    pub async fn get_owner_preference(&self) -> Result<Option<StoredPreference>, StoreError> {
        let connection = self.connection.lock().await;
        Self::get_owner_preference_locked(&connection).await
    }

    pub(crate) async fn get_owner_preference_locked(
        connection: &Connection,
    ) -> Result<Option<StoredPreference>, StoreError> {
        let mut rows = connection
            .query(
                "SELECT preference_json, updated_at FROM owner_preference WHERE id = 1",
                (),
            )
            .await?;
        let Some(row) = rows.next().await? else {
            return Ok(None);
        };
        let raw_json: String = row.get(0)?;
        let updated_at = parse_rfc3339_utc(&row.get::<String>(1)?, "updated_at")?;
        if let Ok(stored) = serde_json::from_str::<StoredOwnerPreference>(&raw_json) {
            return Ok(Some(StoredPreference {
                preference: stored.preference,
                source: stored.source,
                updated_at,
            }));
        }
        let preference: NotificationPreference = serde_json::from_str(&raw_json)?;
        Ok(Some(StoredPreference {
            preference,
            source: PreferenceSource::User,
            updated_at,
        }))
    }

    async fn write_owner_preference_locked(
        connection: &Connection,
        preference: &NotificationPreference,
        source: PreferenceSource,
    ) -> Result<(), StoreError> {
        let now_text = truncate_to_seconds(Utc::now()).to_rfc3339_opts(SecondsFormat::Secs, true);
        let payload = serde_json::to_string(&StoredOwnerPreference {
            preference: preference.clone(),
            source,
        })?;
        connection
            .execute(
                "INSERT INTO owner_preference (id, preference_json, updated_at)
                 VALUES (1, ?1, ?2)
                 ON CONFLICT(id) DO UPDATE SET
                    preference_json = excluded.preference_json,
                    updated_at = excluded.updated_at",
                [Value::Text(payload), Value::Text(now_text)],
            )
            .await?;
        Ok(())
    }

    async fn effective_preference_locked(
        connection: &Connection,
    ) -> Result<NotificationPreference, StoreError> {
        Ok(Self::get_owner_preference_locked(connection)
            .await?
            .map(|stored| stored.preference)
            .unwrap_or_default())
    }

    // -----------------------------------------------------------------------
    // Trigger CRUD
    // -----------------------------------------------------------------------

    pub async fn create_trigger(&self, new_trigger: NewTrigger) -> Result<Trigger, StoreError> {
        let now = truncate_to_seconds(Utc::now());
        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            Self::create_trigger_locked(&connection, new_trigger, now).await
        })
        .await
    }

    pub(crate) async fn create_trigger_locked(
        connection: &Connection,
        new_trigger: NewTrigger,
        now: DateTime<Utc>,
    ) -> Result<Trigger, StoreError> {
        let title = new_trigger.title.trim().to_owned();
        if title.is_empty() {
            return Err(StoreError::InvalidInput(
                "trigger `title` cannot be empty".to_owned(),
            ));
        }

        let delivery_mode = new_trigger
            .delivery_mode
            .unwrap_or_else(|| new_trigger.condition.default_delivery_mode());
        new_trigger.condition.validate(delivery_mode)?;

        let owner_pref = Self::effective_preference_locked(connection).await?;

        for entity_id in &new_trigger.linked_entities {
            Self::ensure_active_entry_locked(connection, entity_id, "linked_entities").await?;
        }
        if let Some(ref context_id) = new_trigger.context_entity_id {
            Self::ensure_active_entry_locked(connection, context_id, "context_entity_id").await?;
        }

        let mut row_date: Option<NaiveDate> = None;
        let mut source_table: Option<TableSlug> = None;
        let mut source_row_id: Option<RowId> = None;
        let mut linked_row = new_trigger.linked_row;

        if let Some(ref lrow) = linked_row {
            let table_rec = Self::fetch_table_locked(connection, &lrow.table).await?;
            if table_rec.schema.status == TableStatus::Archived {
                return Err(StoreError::InvalidInput(format!(
                    "linked_row references archived table `{}`",
                    lrow.table
                )));
            }
            let row = Self::fetch_row_locked(connection, &table_rec.schema, &lrow.row_id).await?;
            if row.status == RowStatus::Archived {
                return Err(StoreError::InvalidInput(format!(
                    "linked_row references archived row `{}` in `{}`",
                    lrow.row_id, lrow.table
                )));
            }
            source_table = Some(lrow.table.clone());
            source_row_id = Some(lrow.row_id.clone());
        }

        match &new_trigger.condition {
            TriggerCondition::Once { .. }
            | TriggerCondition::Cron { .. }
            | TriggerCondition::Deadline { .. } => {}
            TriggerCondition::DataDateRelative {
                table,
                row_id,
                date_column,
                timezone,
                ..
            } => {
                let table_rec = Self::fetch_table_locked(connection, table).await?;
                if table_rec.schema.status == TableStatus::Archived {
                    return Err(StoreError::InvalidInput(format!(
                        "data_date_relative references archived table `{table}`"
                    )));
                }
                let Some(col_def) = table_rec.schema.column(date_column) else {
                    return Err(StoreError::InvalidInput(format!(
                        "unknown column `{date_column}` on table `{table}`"
                    )));
                };
                if !matches!(col_def.column_type, ColumnType::Date | ColumnType::DateTime) {
                    return Err(StoreError::InvalidInput(format!(
                        "column `{date_column}` on `{table}` must have type `date` or `date_time`"
                    )));
                }
                let row = Self::fetch_row_locked(connection, &table_rec.schema, row_id).await?;
                if row.status == RowStatus::Archived {
                    return Err(StoreError::InvalidInput(format!(
                        "data_date_relative references archived row `{row_id}` in `{table}`"
                    )));
                }
                let tz = match timezone.as_deref() {
                    Some(raw) => parse_timezone(raw)?,
                    None => owner_pref.timezone,
                };
                row_date = extract_row_date(&row, date_column, tz);
                source_table = Some(table.clone());
                source_row_id = Some(row_id.clone());
                if linked_row.is_none() {
                    linked_row = Some(LinkedRowRef {
                        table: table.clone(),
                        row_id: row_id.clone(),
                    });
                }
            }
            TriggerCondition::DataThreshold { query, .. } => {
                let records = Self::load_all_table_records_locked(connection).await?;
                let catalog = TableCatalog::new(records.into_iter().map(|r| r.schema));
                let compiled = query.compile(&catalog)?;
                if compiled.columns.len() != 1 {
                    return Err(StoreError::InvalidInput(
                        "data_threshold query must select exactly one scalar column".to_owned(),
                    ));
                }
                if !matches!(
                    compiled.columns[0].kind,
                    ProjectedValueKind::Integer
                        | ProjectedValueKind::AggregateInteger
                        | ProjectedValueKind::Decimal
                        | ProjectedValueKind::AggregateFloat
                        | ProjectedValueKind::Money
                ) {
                    return Err(StoreError::InvalidInput(format!(
                        "data_threshold query column `{}` must be numeric or money",
                        compiled.columns[0].name
                    )));
                }
            }
            TriggerCondition::Drift {
                entity_id,
                check_tables,
                ..
            } => {
                Self::ensure_active_entry_locked(connection, entity_id, "drift.entity_id").await?;
                for slug in check_tables {
                    let table_rec = Self::fetch_table_locked(connection, slug).await?;
                    if table_rec.schema.status == TableStatus::Archived {
                        return Err(StoreError::InvalidInput(format!(
                            "drift.check_tables contains archived table `{slug}`"
                        )));
                    }
                }
            }
            TriggerCondition::Context { entity_id, .. } => {
                Self::ensure_active_entry_locked(connection, entity_id, "context.entity_id")
                    .await?;
            }
        }

        let context_entity_id = match (&new_trigger.condition, new_trigger.context_entity_id) {
            (TriggerCondition::Context { entity_id, .. }, Some(explicit)) => {
                if &explicit != entity_id {
                    return Err(StoreError::InvalidInput(
                        "context trigger `context_entity_id` must match `condition.entity_id`"
                            .to_owned(),
                    ));
                }
                Some(explicit)
            }
            (TriggerCondition::Context { entity_id, .. }, None) => Some(entity_id.clone()),
            (TriggerCondition::Drift { entity_id, .. }, None) => Some(entity_id.clone()),
            (_, explicit) => explicit,
        };

        let mut linked_entities = Vec::new();
        let mut seen_entities = BTreeSet::new();
        for eid in new_trigger.linked_entities {
            if seen_entities.insert(eid.clone()) {
                linked_entities.push(eid);
            }
        }
        if let Some(ref ctx_id) = context_entity_id
            && seen_entities.insert(ctx_id.clone())
        {
            linked_entities.push(ctx_id.clone());
        }

        let next_eval_at =
            compute_initial_next_eval_at(&new_trigger.condition, now, &owner_pref, row_date)?
                .map(truncate_to_seconds);

        let trigger = Trigger {
            trigger_id: new_trigger_id()?,
            title,
            body: new_trigger
                .body
                .map(|b| b.trim_end().to_owned())
                .filter(|b| !b.is_empty()),
            condition: new_trigger.condition,
            delivery_mode,
            state: TriggerState::Armed,
            next_eval_at,
            last_fired_at: None,
            linked_entities,
            linked_row,
            context_entity_id,
            channels: new_trigger.channels,
            created_at: now,
            updated_at: now,
        };

        Self::insert_trigger_row_locked(
            connection,
            &trigger,
            source_table.as_ref(),
            source_row_id.as_ref(),
        )
        .await?;
        Ok(trigger)
    }

    pub async fn get_trigger(&self, trigger_id: &TriggerId) -> Result<Trigger, StoreError> {
        let connection = self.connection.lock().await;
        Self::fetch_trigger_locked(&connection, trigger_id).await
    }

    pub async fn get_trigger_with_events(
        &self,
        trigger_id: &TriggerId,
    ) -> Result<(Trigger, Vec<AttentionEventRecord>), StoreError> {
        let connection = self.connection.lock().await;
        let trigger = Self::fetch_trigger_locked(&connection, trigger_id).await?;
        let events = Self::fetch_trigger_events_locked(&connection, trigger_id).await?;
        Ok((trigger, events))
    }

    pub async fn list_attention_events(
        &self,
        limit: usize,
    ) -> Result<Vec<AttentionEventRecord>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let connection = self.connection.lock().await;
        let mut rows = connection
            .query(
                "SELECT event_json FROM attention_events
                 ORDER BY created_at DESC, event_id DESC
                 LIMIT ?1",
                [Value::Integer(limit as i64)],
            )
            .await?;
        let mut events: Vec<AttentionEvent> = Vec::new();
        while let Some(row) = rows.next().await? {
            events.push(serde_json::from_str(&row.get::<String>(0)?)?);
        }
        drop(rows);
        Self::attach_delivery_attempts_locked(&connection, events).await
    }

    pub async fn list_triggers(&self, filter: &TriggerFilter) -> Result<Vec<Trigger>, StoreError> {
        if filter.limit == 0 {
            return Ok(Vec::new());
        }
        let connection = self.connection.lock().await;
        let mut clauses = Vec::new();
        let mut params: Vec<Value> = Vec::new();

        if let Some(state) = filter.state {
            params.push(Value::Text(state.as_str().to_owned()));
            clauses.push(format!("state = ?{}", params.len()));
        }
        if let Some(kind) = filter.condition_kind {
            params.push(Value::Text(kind.as_str().to_owned()));
            clauses.push(format!("condition_kind = ?{}", params.len()));
        }
        if let Some(ref entity_id) = filter.context_entity_id {
            params.push(Value::Text(entity_id.as_str().to_owned()));
            clauses.push(format!("context_entity_id = ?{}", params.len()));
        }

        let where_clause = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        let limit_idx = params.len() + 1;
        params.push(Value::Integer(filter.limit as i64));
        let offset_idx = params.len() + 1;
        params.push(Value::Integer(filter.offset as i64));

        let sql = format!(
            "SELECT trigger_json FROM triggers
             {where_clause}
             ORDER BY created_at DESC, trigger_id DESC
             LIMIT ?{limit_idx} OFFSET ?{offset_idx}"
        );
        let mut rows = connection.query(&sql, params).await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            out.push(serde_json::from_str(&row.get::<String>(0)?)?);
        }
        Ok(out)
    }

    pub async fn mark_trigger_done(&self, trigger_id: &TriggerId) -> Result<Trigger, StoreError> {
        self.transition_trigger_terminal(trigger_id, TriggerState::Done)
            .await
    }

    pub async fn dismiss_trigger(&self, trigger_id: &TriggerId) -> Result<Trigger, StoreError> {
        self.transition_trigger_terminal(trigger_id, TriggerState::Dismissed)
            .await
    }

    async fn transition_trigger_terminal(
        &self,
        trigger_id: &TriggerId,
        target_state: TriggerState,
    ) -> Result<Trigger, StoreError> {
        let now = truncate_to_seconds(Utc::now());
        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            let mut trigger = Self::fetch_trigger_locked(&connection, trigger_id).await?;
            trigger.state = target_state;
            trigger.next_eval_at = None;
            trigger.updated_at = now;
            Self::update_trigger_row_locked(&connection, &trigger).await?;
            Ok(trigger)
        })
        .await
    }

    pub async fn snooze_trigger(
        &self,
        trigger_id: &TriggerId,
        until: DateTime<Utc>,
    ) -> Result<Trigger, StoreError> {
        let now = truncate_to_seconds(Utc::now());
        let until = truncate_to_seconds(until);
        if until <= now {
            return Err(StoreError::InvalidInput(
                "snooze `until` timestamp must be in the future".to_owned(),
            ));
        }
        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            let mut trigger = Self::fetch_trigger_locked(&connection, trigger_id).await?;
            if trigger.state.is_terminal() {
                return Err(StoreError::Conflict(format!(
                    "cannot snooze trigger `{trigger_id}` in `{}` state",
                    trigger.state.kind_str()
                )));
            }
            trigger.state = TriggerState::Snoozed { until };
            trigger.next_eval_at = Some(until);
            trigger.updated_at = now;
            Self::update_trigger_row_locked(&connection, &trigger).await?;
            Ok(trigger)
        })
        .await
    }

    // -----------------------------------------------------------------------
    // Reactive Row-Change Hook (runs in caller's SQLite transaction)
    // -----------------------------------------------------------------------

    pub(crate) async fn recompute_date_relative_triggers_locked(
        connection: &Connection,
        table_slug: &TableSlug,
        row: &TableRow,
        now: DateTime<Utc>,
    ) -> Result<usize, StoreError> {
        let mut rows = connection
            .query(
                "SELECT trigger_json FROM triggers
                 WHERE source_table = ?1
                   AND source_row_id = ?2
                   AND state = 'armed'
                   AND condition_kind = 'data_date_relative'",
                [
                    Value::Text(table_slug.as_str().to_owned()),
                    Value::Text(row.row_id.as_str().to_owned()),
                ],
            )
            .await?;

        let mut triggers: Vec<Trigger> = Vec::new();
        while let Some(db_row) = rows.next().await? {
            triggers.push(serde_json::from_str(&db_row.get::<String>(0)?)?);
        }
        drop(rows);

        if triggers.is_empty() {
            return Ok(0);
        }

        let owner_pref = Self::effective_preference_locked(connection).await?;
        let now = truncate_to_seconds(now);
        let mut updated_count = 0usize;

        for mut trigger in triggers {
            let TriggerCondition::DataDateRelative {
                ref date_column,
                offset_days,
                deliver_at_local,
                ref timezone,
                ..
            } = trigger.condition
            else {
                continue;
            };

            let next_eval = if row.status == RowStatus::Archived {
                None
            } else {
                let tz = match timezone.as_deref() {
                    Some(raw) => parse_timezone(raw)?,
                    None => owner_pref.timezone,
                };
                extract_row_date(row, date_column, tz).and_then(|base_date| {
                    compute_data_date_relative_eval_at(base_date, offset_days, deliver_at_local, tz)
                })
            }
            .map(truncate_to_seconds);

            trigger.next_eval_at = next_eval;
            trigger.updated_at = now;
            Self::update_trigger_row_locked(connection, &trigger).await?;
            updated_count += 1;
        }

        Ok(updated_count)
    }

    pub(crate) async fn clear_date_relative_triggers_for_row_locked(
        connection: &Connection,
        table_slug: &TableSlug,
        row_id: &RowId,
        now: DateTime<Utc>,
    ) -> Result<usize, StoreError> {
        let mut rows = connection
            .query(
                "SELECT trigger_json FROM triggers
                 WHERE source_table = ?1
                   AND source_row_id = ?2
                   AND state = 'armed'
                   AND condition_kind = 'data_date_relative'",
                [
                    Value::Text(table_slug.as_str().to_owned()),
                    Value::Text(row_id.as_str().to_owned()),
                ],
            )
            .await?;

        let mut triggers: Vec<Trigger> = Vec::new();
        while let Some(db_row) = rows.next().await? {
            triggers.push(serde_json::from_str(&db_row.get::<String>(0)?)?);
        }
        drop(rows);

        let now = truncate_to_seconds(now);
        let mut cleared = 0usize;
        for mut trigger in triggers {
            trigger.next_eval_at = None;
            trigger.updated_at = now;
            Self::update_trigger_row_locked(connection, &trigger).await?;
            cleared += 1;
        }
        Ok(cleared)
    }

    // -----------------------------------------------------------------------
    // Evaluation Engine
    // -----------------------------------------------------------------------

    pub async fn evaluate_due_triggers(
        &self,
        now: DateTime<Utc>,
    ) -> Result<TriggerEvaluationReport, StoreError> {
        let now = truncate_to_seconds(now);
        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            let owner_pref = Self::effective_preference_locked(&connection).await?;
            let mut rows = connection
                .query(
                    "SELECT trigger_json FROM triggers
                     WHERE state IN ('armed', 'snoozed')
                       AND condition_kind != 'context'
                       AND delivery_mode != 'pull_only'
                     ORDER BY next_eval_at ASC, created_at ASC, trigger_id ASC",
                    (),
                )
                .await?;
            let mut candidates: Vec<Trigger> = Vec::new();
            while let Some(row) = rows.next().await? {
                candidates.push(serde_json::from_str(&row.get::<String>(0)?)?);
            }
            drop(rows);

            let mut report = TriggerEvaluationReport::default();

            for mut trigger in candidates {
                let snooze_expired = match trigger.state {
                    TriggerState::Snoozed { until } => {
                        if until > now {
                            report.next_wake = earliest_time(report.next_wake, Some(until));
                            continue;
                        }
                        true
                    }
                    TriggerState::Armed => false,
                    _ => continue,
                };

                let mut trigger_changed = false;
                let mut event_to_record: Option<AttentionEvent> = None;

                match trigger.condition.clone() {
                    TriggerCondition::Once { at } => {
                        let eval_at = trigger.next_eval_at.unwrap_or(at);
                        if snooze_expired || eval_at <= now {
                            let slot = if snooze_expired {
                                format!(
                                    "snooze:{}",
                                    eval_at.to_rfc3339_opts(SecondsFormat::Secs, true)
                                )
                            } else {
                                "once".to_owned()
                            };
                            event_to_record =
                                Some(build_attention_event(&trigger, slot, None, now));
                            trigger.state = TriggerState::Fired;
                            trigger.next_eval_at = None;
                            trigger.last_fired_at = Some(now);
                            trigger.updated_at = now;
                            trigger_changed = true;
                        } else {
                            report.next_wake = earliest_time(report.next_wake, Some(eval_at));
                        }
                    }
                    TriggerCondition::Cron { expr, timezone } => {
                        let cron: CronSchedule =
                            expr.parse().map_err(|err: mnemosyne_notify::CronError| {
                                StoreError::InvalidInput(format!("corrupt cron `{expr}`: {err}"))
                            })?;
                        let tz = parse_timezone(&timezone)?;
                        let eval_at = trigger
                            .next_eval_at
                            .or_else(|| cron.next_after(trigger.created_at, tz));
                        if let Some(due_at) = eval_at {
                            if snooze_expired || due_at <= now {
                                let slot = format!(
                                    "cron:{}",
                                    due_at.to_rfc3339_opts(SecondsFormat::Secs, true)
                                );
                                event_to_record =
                                    Some(build_attention_event(&trigger, slot, None, now));
                                let next = cron.next_after(now, tz).map(truncate_to_seconds);
                                trigger.last_fired_at = Some(now);
                                trigger.next_eval_at = next;
                                trigger.state = if next.is_some() {
                                    TriggerState::Armed
                                } else {
                                    TriggerState::Fired
                                };
                                trigger.updated_at = now;
                                trigger_changed = true;
                                if let Some(wake) = next
                                    && wake > now
                                {
                                    report.next_wake = earliest_time(report.next_wake, Some(wake));
                                }
                            } else {
                                report.next_wake = earliest_time(report.next_wake, Some(due_at));
                            }
                        }
                    }
                    TriggerCondition::Deadline { due, lead_days } => {
                        let due_now = snooze_expired
                            || trigger.next_eval_at.is_some_and(|eval_at| eval_at <= now);
                        if due_now {
                            let ready =
                                latest_ready_deadline_slot(due, &lead_days, &owner_pref, now);
                            if let Some((slot, _slot_ts)) = ready {
                                event_to_record =
                                    Some(build_attention_event(&trigger, slot, None, now));
                                trigger.last_fired_at = Some(now);
                            } else if snooze_expired {
                                let slot = format!(
                                    "snooze:{}",
                                    now.to_rfc3339_opts(SecondsFormat::Secs, true)
                                );
                                event_to_record =
                                    Some(build_attention_event(&trigger, slot, None, now));
                                trigger.last_fired_at = Some(now);
                            }
                            let next = next_deadline_slot_after(due, &lead_days, &owner_pref, now)
                                .map(|(_, ts)| truncate_to_seconds(ts));
                            trigger.next_eval_at = next;
                            trigger.state = if next.is_some() {
                                TriggerState::Armed
                            } else {
                                TriggerState::Fired
                            };
                            trigger.updated_at = now;
                            trigger_changed = true;
                            if let Some(wake) = next
                                && wake > now
                            {
                                report.next_wake = earliest_time(report.next_wake, Some(wake));
                            }
                        } else if let Some(wake) = trigger.next_eval_at
                            && wake > now
                        {
                            report.next_wake = earliest_time(report.next_wake, Some(wake));
                        }
                    }
                    TriggerCondition::DataDateRelative {
                        table,
                        row_id,
                        timezone,
                        ..
                    } => {
                        let Some(eval_at) = trigger.next_eval_at else {
                            continue;
                        };
                        if snooze_expired || eval_at <= now {
                            let table_rec = Self::fetch_table_locked(&connection, &table).await;
                            let row_active = match table_rec {
                                Ok(rec) if rec.schema.status == TableStatus::Active => {
                                    Self::fetch_row_locked(&connection, &rec.schema, &row_id)
                                        .await
                                        .is_ok_and(|r| r.status == RowStatus::Active)
                                }
                                _ => false,
                            };
                            if row_active {
                                let tz = match timezone.as_deref() {
                                    Some(raw) => parse_timezone(raw)?,
                                    None => owner_pref.timezone,
                                };
                                let slot = format!(
                                    "date-relative:{}",
                                    eval_at.with_timezone(&tz).date_naive()
                                );
                                event_to_record =
                                    Some(build_attention_event(&trigger, slot, None, now));
                                trigger.state = TriggerState::Fired;
                                trigger.next_eval_at = None;
                                trigger.last_fired_at = Some(now);
                                trigger.updated_at = now;
                                trigger_changed = true;
                            } else {
                                trigger.next_eval_at = None;
                                trigger.updated_at = now;
                                trigger_changed = true;
                            }
                        } else if eval_at > now {
                            report.next_wake = earliest_time(report.next_wake, Some(eval_at));
                        }
                    }
                    TriggerCondition::DataThreshold {
                        query,
                        operator,
                        threshold,
                        cooldown_hours,
                    } => {
                        let eval_due = snooze_expired
                            || trigger.next_eval_at.is_none_or(|eval_at| eval_at <= now);
                        if !eval_due {
                            if let Some(wake) = trigger.next_eval_at
                                && wake > now
                            {
                                report.next_wake = earliest_time(report.next_wake, Some(wake));
                            }
                            continue;
                        }

                        let cooldown = Duration::hours(i64::from(cooldown_hours));
                        if cooldown_hours > 0
                            && let Some(last_at) = Self::last_attention_event_at_locked(
                                &connection,
                                &trigger.trigger_id,
                            )
                            .await?
                            && now < last_at + cooldown
                        {
                            let wake = truncate_to_seconds(last_at + cooldown);
                            if trigger.state != TriggerState::Armed
                                || trigger.next_eval_at != Some(wake)
                            {
                                trigger.state = TriggerState::Armed;
                                trigger.next_eval_at = Some(wake);
                                trigger.updated_at = now;
                                trigger_changed = true;
                            }
                            if wake > now {
                                report.next_wake = earliest_time(report.next_wake, Some(wake));
                            }
                            if trigger_changed {
                                Self::update_trigger_row_locked(&connection, &trigger).await?;
                            }
                            continue;
                        }

                        if let Some(actual) =
                            Self::evaluate_threshold_query_locked(&connection, &query).await?
                            && operator.evaluate(actual, threshold)
                        {
                            let slot = format!(
                                "threshold:{}",
                                now.to_rfc3339_opts(SecondsFormat::Secs, true)
                            );
                            let mut evt = build_attention_event(&trigger, slot, Some(actual), now);
                            evt.event_id = new_attention_event_id()?;
                            event_to_record = Some(evt);
                            trigger.last_fired_at = Some(now);
                            if cooldown_hours > 0 {
                                let wake = truncate_to_seconds(now + cooldown);
                                trigger.state = TriggerState::Armed;
                                trigger.next_eval_at = Some(wake);
                                report.next_wake = earliest_time(report.next_wake, Some(wake));
                            } else {
                                trigger.state = TriggerState::Fired;
                                trigger.next_eval_at = None;
                            }
                            trigger.updated_at = now;
                            trigger_changed = true;
                        } else if snooze_expired || trigger.state != TriggerState::Armed {
                            trigger.state = TriggerState::Armed;
                            trigger.next_eval_at = Some(now);
                            trigger.updated_at = now;
                            trigger_changed = true;
                        }
                    }
                    TriggerCondition::Drift {
                        entity_id,
                        max_silence_days,
                        check_tables,
                    } => {
                        let eval_due = snooze_expired
                            || trigger.next_eval_at.is_none_or(|eval_at| eval_at <= now);
                        if !eval_due {
                            if let Some(wake) = trigger.next_eval_at
                                && wake > now
                            {
                                report.next_wake = earliest_time(report.next_wake, Some(wake));
                            }
                            continue;
                        }

                        let Some(last_activity) = Self::latest_entity_activity_locked(
                            &connection,
                            &entity_id,
                            &check_tables,
                        )
                        .await?
                        else {
                            continue;
                        };
                        let max_silence = Duration::days(i64::from(max_silence_days));
                        let silence = now.signed_duration_since(last_activity);

                        if silence > max_silence {
                            let cooldown = Duration::days(i64::from(max_silence_days.max(1)));
                            if let Some(last_at) = Self::last_attention_event_at_locked(
                                &connection,
                                &trigger.trigger_id,
                            )
                            .await?
                                && now < last_at + cooldown
                            {
                                let wake = truncate_to_seconds(last_at + cooldown);
                                if trigger.state != TriggerState::Armed
                                    || trigger.next_eval_at != Some(wake)
                                {
                                    trigger.state = TriggerState::Armed;
                                    trigger.next_eval_at = Some(wake);
                                    trigger.updated_at = now;
                                    trigger_changed = true;
                                }
                                if wake > now {
                                    report.next_wake = earliest_time(report.next_wake, Some(wake));
                                }
                            } else {
                                let slot = format!(
                                    "drift:{}",
                                    now.to_rfc3339_opts(SecondsFormat::Secs, true)
                                );
                                let mut evt = build_attention_event(&trigger, slot, None, now);
                                evt.event_id = new_attention_event_id()?;
                                event_to_record = Some(evt);
                                let wake = truncate_to_seconds(now + cooldown);
                                trigger.state = TriggerState::Armed;
                                trigger.last_fired_at = Some(now);
                                trigger.next_eval_at = Some(wake);
                                trigger.updated_at = now;
                                trigger_changed = true;
                                if wake > now {
                                    report.next_wake = earliest_time(report.next_wake, Some(wake));
                                }
                            }
                        } else {
                            let wake = truncate_to_seconds(
                                last_activity + max_silence + Duration::seconds(1),
                            );
                            if trigger.state != TriggerState::Armed
                                || trigger.next_eval_at != Some(wake)
                            {
                                trigger.state = TriggerState::Armed;
                                trigger.next_eval_at = Some(wake);
                                trigger.updated_at = now;
                                trigger_changed = true;
                            }
                            if wake > now {
                                report.next_wake = earliest_time(report.next_wake, Some(wake));
                            }
                        }
                    }
                    TriggerCondition::Context { .. } => continue,
                }

                if let Some(event) = event_to_record
                    && Self::insert_attention_event_if_absent_locked(&connection, &event).await?
                {
                    report.fired_events.push(event);
                }

                if trigger_changed {
                    Self::update_trigger_row_locked(&connection, &trigger).await?;
                }
            }

            Ok(report)
        })
        .await
    }

    // -----------------------------------------------------------------------
    // Delivery Queries & Attempt Logging
    // -----------------------------------------------------------------------

    pub async fn pending_trigger_deliveries(
        &self,
        now: DateTime<Utc>,
        max_attempts: u32,
    ) -> Result<PendingTriggerDeliveries, StoreError> {
        let now = truncate_to_seconds(now);
        let connection = self.connection.lock().await;
        let owner_pref = Self::effective_preference_locked(&connection).await?;
        let mut rows = connection
            .query(
                "SELECT e.event_json, t.trigger_json, t.state
                 FROM attention_events e
                 JOIN triggers t ON t.trigger_id = e.trigger_id
                 WHERE t.state NOT IN ('done', 'dismissed')
                 ORDER BY e.created_at ASC, e.event_id ASC",
                (),
            )
            .await?;

        let mut events_with_triggers: Vec<(AttentionEvent, Trigger)> = Vec::new();
        while let Some(row) = rows.next().await? {
            let event: AttentionEvent = serde_json::from_str(&row.get::<String>(0)?)?;
            let trigger: Trigger = serde_json::from_str(&row.get::<String>(1)?)?;
            events_with_triggers.push((event, trigger));
        }
        drop(rows);

        let mut result = PendingTriggerDeliveries::default();
        let mut digest_by_channel: BTreeMap<String, Vec<(AttentionEvent, u32)>> = BTreeMap::new();
        let local_now = now.with_timezone(&owner_pref.timezone);
        let today_local = local_now.date_naive();
        let digest_open_today = local_now.time() >= owner_pref.deliver_at.0;

        for (event, trigger) in events_with_triggers {
            if event.delivery_mode == DeliveryMode::PullOnly {
                continue;
            }
            let target_channels: Vec<String> = if !trigger.channels.is_empty() {
                trigger.channels.iter().map(ToString::to_string).collect()
            } else if owner_pref.enabled {
                owner_pref
                    .channels
                    .iter()
                    .map(ToString::to_string)
                    .collect()
            } else {
                Vec::new()
            };

            if target_channels.is_empty() {
                continue;
            }

            if event.delivery_mode == DeliveryMode::Digest {
                let event_date_local = event
                    .created_at
                    .with_timezone(&owner_pref.timezone)
                    .date_naive();
                let ready = event_date_local < today_local || digest_open_today;
                if !ready {
                    let wake =
                        local_to_utc(today_local, owner_pref.deliver_at.0, owner_pref.timezone);
                    result.digest_next_wake = earliest_time(result.digest_next_wake, Some(wake));
                    continue;
                }
            }

            for channel_name in target_channels {
                let (resolved, attempts) = Self::channel_attempt_status_locked(
                    &connection,
                    &event.event_id,
                    &channel_name,
                )
                .await?;
                if resolved || attempts >= max_attempts {
                    continue;
                }
                match event.delivery_mode {
                    DeliveryMode::Push => result.push_items.push(PendingPushDelivery {
                        event: event.clone(),
                        channel_name,
                        attempts,
                    }),
                    DeliveryMode::Digest => digest_by_channel
                        .entry(channel_name)
                        .or_default()
                        .push((event.clone(), attempts)),
                    DeliveryMode::PullOnly => {}
                }
            }
        }

        for (channel_name, items) in digest_by_channel {
            result.digest_batches.push(PendingDigestBatch {
                channel_name,
                items,
            });
        }

        Ok(result)
    }

    pub async fn record_delivery_attempts(
        &self,
        attempts: &[NewDeliveryAttempt],
    ) -> Result<(), StoreError> {
        if attempts.is_empty() {
            return Ok(());
        }
        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            for attempt in attempts {
                connection
                    .execute(
                        "INSERT INTO delivery_attempts (
                            event_id, channel_name, status, error_message, attempted_at
                         ) VALUES (?1, ?2, ?3, ?4, ?5)",
                        [
                            Value::Text(attempt.event_id.clone()),
                            Value::Text(attempt.channel_name.clone()),
                            Value::Text(attempt.status.as_str().to_owned()),
                            optional_text(attempt.error_message.as_deref()),
                            Value::Text(
                                truncate_to_seconds(attempt.attempted_at)
                                    .to_rfc3339_opts(SecondsFormat::Secs, true),
                            ),
                        ],
                    )
                    .await?;
            }
            Ok(())
        })
        .await
    }

    // -----------------------------------------------------------------------
    // Briefing Query
    // -----------------------------------------------------------------------

    pub async fn get_briefing(
        &self,
        entity_id: Option<&EntryId>,
        scope: BriefingScope,
        now: DateTime<Utc>,
    ) -> Result<BriefingReport, StoreError> {
        let now = truncate_to_seconds(now);
        let connection = self.connection.lock().await;
        let owner_pref = Self::effective_preference_locked(&connection).await?;
        let today = now.with_timezone(&owner_pref.timezone).date_naive();
        let horizon_date = match scope {
            BriefingScope::Today | BriefingScope::Context => today,
            BriefingScope::Week => today + Duration::days(7),
        };
        let end_of_day = NaiveTime::from_hms_opt(23, 59, 59).expect("valid end of day");
        let horizon_end = local_to_utc(horizon_date, end_of_day, owner_pref.timezone);

        let mut rows = connection
            .query(
                "SELECT trigger_json FROM triggers
                 WHERE state NOT IN ('done', 'dismissed')
                 ORDER BY next_eval_at ASC, created_at DESC, trigger_id DESC",
                (),
            )
            .await?;

        let mut active_triggers: Vec<Trigger> = Vec::new();
        while let Some(row) = rows.next().await? {
            active_triggers.push(serde_json::from_str(&row.get::<String>(0)?)?);
        }
        drop(rows);

        let mut due_triggers = Vec::new();
        let mut context_triggers = Vec::new();
        let mut drift_warnings = Vec::new();

        for trigger in active_triggers {
            if let Some(filter_eid) = entity_id
                && !trigger_matches_entity(&trigger, filter_eid)
            {
                continue;
            }

            match &trigger.condition {
                TriggerCondition::Context { .. } => {
                    if entity_id.is_some() || scope == BriefingScope::Context {
                        context_triggers.push(trigger);
                    }
                }
                TriggerCondition::Drift {
                    entity_id: drift_eid,
                    max_silence_days,
                    check_tables,
                } => {
                    let last_activity =
                        Self::latest_entity_activity_locked(&connection, drift_eid, check_tables)
                            .await?;
                    if let Some(last_activity_at) = last_activity {
                        let silence = now.signed_duration_since(last_activity_at);
                        let silence_days = silence.num_days();
                        let exceeded = silence > Duration::days(i64::from(*max_silence_days));
                        if exceeded
                            || trigger.state == TriggerState::Fired
                            || trigger.last_fired_at.is_some()
                        {
                            let drift_eid = drift_eid.clone();
                            let entity_title = Self::fetch_entry_locked(&connection, &drift_eid)
                                .await
                                .ok()
                                .map(|e| e.title);
                            drift_warnings.push(DriftWarning {
                                trigger,
                                entity_id: drift_eid,
                                entity_title,
                                last_activity_at,
                                silence_days,
                            });
                        }
                    }
                }
                _ => {
                    if trigger.delivery_mode == DeliveryMode::PullOnly {
                        continue;
                    }
                    let is_due = match trigger.state {
                        TriggerState::Fired => true,
                        TriggerState::Snoozed { until } => until <= horizon_end,
                        TriggerState::Armed => match &trigger.condition {
                            TriggerCondition::Once { at } => *at <= horizon_end,
                            TriggerCondition::Cron { .. } => {
                                trigger.next_eval_at.is_some_and(|t| t <= horizon_end)
                            }
                            TriggerCondition::Deadline { due, .. } => {
                                *due <= horizon_date
                                    || trigger.next_eval_at.is_some_and(|t| t <= horizon_end)
                            }
                            TriggerCondition::DataDateRelative { .. } => {
                                trigger.next_eval_at.is_some_and(|t| t <= horizon_end)
                            }
                            TriggerCondition::DataThreshold { .. } => {
                                trigger.last_fired_at.is_some()
                            }
                            TriggerCondition::Drift { .. } | TriggerCondition::Context { .. } => {
                                false
                            }
                        },
                        TriggerState::Done | TriggerState::Dismissed => false,
                    };
                    if is_due {
                        due_triggers.push(trigger);
                    }
                }
            }
        }

        let today_text = today.format("%Y-%m-%d").to_string();
        let mut stale_rows = match entity_id {
            Some(eid) => {
                connection
                    .query(
                        "SELECT DISTINCT e.entry_id, e.slug, e.entry_type, e.title, e.status, e.stale_after
                         FROM entries e
                         LEFT JOIN entry_links l ON l.source_id = e.entry_id
                         WHERE e.status != 'archived'
                           AND e.stale_after IS NOT NULL
                           AND e.stale_after <= ?1
                           AND (e.entry_id = ?2 OR l.target_id = ?2)
                         ORDER BY e.stale_after ASC, e.entry_id ASC",
                        [
                            Value::Text(today_text),
                            Value::Text(eid.as_str().to_owned()),
                        ],
                    )
                    .await?
            }
            None => {
                connection
                    .query(
                        "SELECT entry_id, slug, entry_type, title, status, stale_after
                         FROM entries
                         WHERE status != 'archived'
                           AND stale_after IS NOT NULL
                           AND stale_after <= ?1
                         ORDER BY stale_after ASC, entry_id ASC",
                        [Value::Text(today_text)],
                    )
                    .await?
            }
        };

        let mut stale_entries = Vec::new();
        while let Some(row) = stale_rows.next().await? {
            let entry_id = EntryId::new(&row.get::<String>(0)?)?;
            let slug = row
                .get::<Option<String>>(1)?
                .map(|raw| EntrySlug::new(&raw))
                .transpose()?;
            let entry_type: String = row.get(2)?;
            let title: String = row.get(3)?;
            let status: String = row.get(4)?;
            let stale_after_raw: String = row.get(5)?;
            let stale_after = NaiveDate::parse_from_str(&stale_after_raw, "%Y-%m-%d")
                .map_err(|err| StoreError::InvalidInput(format!("invalid stale_after: {err}")))?;
            stale_entries.push(StaleEntrySummary {
                entry_id,
                slug,
                entry_type,
                title,
                status,
                stale_after,
            });
        }

        Ok(BriefingReport {
            scope,
            entity_id: entity_id.cloned(),
            today,
            due_triggers,
            context_triggers,
            drift_warnings,
            stale_entries,
        })
    }

    /// Gathers triggers active or updated within `[from_date, to_date]` and
    /// computes completion/dismissal statistics for longitudinal pattern analysis.
    pub async fn trigger_stats_in_range(
        &self,
        from_date: NaiveDate,
        to_date: NaiveDate,
    ) -> Result<TriggerPatternStats, StoreError> {
        if from_date > to_date {
            return Ok(TriggerPatternStats::default());
        }
        let from_str = from_date.format("%Y-%m-%d").to_string();
        let to_str = to_date.format("%Y-%m-%d").to_string();
        let connection = self.connection.lock().await;
        let mut rows = connection
            .query(
                "SELECT trigger_json
                 FROM triggers
                 WHERE substr(updated_at, 1, 10) BETWEEN ?1 AND ?2
                    OR substr(created_at, 1, 10) BETWEEN ?1 AND ?2
                 ORDER BY updated_at DESC, trigger_id DESC",
                [Value::Text(from_str), Value::Text(to_str)],
            )
            .await?;

        let mut stats = TriggerPatternStats::default();
        while let Some(row) = rows.next().await? {
            let trigger: Trigger = serde_json::from_str(&row.get::<String>(0)?)?;
            stats.total += 1;
            match trigger.state {
                TriggerState::Done => stats.done += 1,
                TriggerState::Dismissed => stats.dismissed += 1,
                TriggerState::Armed => stats.armed += 1,
                TriggerState::Fired => stats.fired += 1,
                TriggerState::Snoozed { .. } => stats.snoozed += 1,
            }
            *stats
                .by_condition_kind
                .entry(trigger.condition.kind().as_str().to_owned())
                .or_insert(0) += 1;
            stats.triggers.push(trigger);
        }
        Ok(stats)
    }

    // -----------------------------------------------------------------------
    // Internal Helpers
    // -----------------------------------------------------------------------

    async fn ensure_active_entry_locked(
        connection: &Connection,
        entry_id: &EntryId,
        label: &str,
    ) -> Result<(), StoreError> {
        let mut rows = connection
            .query(
                "SELECT status FROM entries WHERE entry_id = ?1",
                [Value::Text(entry_id.as_str().to_owned())],
            )
            .await?;
        let Some(row) = rows.next().await? else {
            return Err(StoreError::InvalidInput(format!(
                "{label} references missing entry `{entry_id}`"
            )));
        };
        let status: LifecycleStatus = row.get::<String>(0)?.parse()?;
        if status == LifecycleStatus::Archived {
            return Err(StoreError::InvalidInput(format!(
                "{label} references archived entry `{entry_id}`"
            )));
        }
        Ok(())
    }

    async fn insert_trigger_row_locked(
        connection: &Connection,
        trigger: &Trigger,
        source_table: Option<&TableSlug>,
        source_row_id: Option<&RowId>,
    ) -> Result<(), StoreError> {
        let trigger_json = serde_json::to_string(trigger)?;
        let next_eval_text = trigger
            .next_eval_at
            .map(|dt| truncate_to_seconds(dt).to_rfc3339_opts(SecondsFormat::Secs, true));
        let created_text =
            truncate_to_seconds(trigger.created_at).to_rfc3339_opts(SecondsFormat::Secs, true);
        let updated_text =
            truncate_to_seconds(trigger.updated_at).to_rfc3339_opts(SecondsFormat::Secs, true);

        connection
            .execute(
                "INSERT INTO triggers (
                    trigger_id, title, body, condition_kind, delivery_mode, state,
                    trigger_json, next_eval_at, source_table, source_row_id,
                    context_entity_id, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                [
                    Value::Text(trigger.trigger_id.as_str().to_owned()),
                    Value::Text(trigger.title.clone()),
                    optional_text(trigger.body.as_deref()),
                    Value::Text(trigger.condition.kind().as_str().to_owned()),
                    Value::Text(trigger.delivery_mode.as_str().to_owned()),
                    Value::Text(trigger.state.kind_str().to_owned()),
                    Value::Text(trigger_json),
                    optional_text(next_eval_text.as_deref()),
                    optional_text(source_table.map(TableSlug::as_str)),
                    optional_text(source_row_id.map(RowId::as_str)),
                    optional_text(trigger.context_entity_id.as_ref().map(EntryId::as_str)),
                    Value::Text(created_text),
                    Value::Text(updated_text),
                ],
            )
            .await?;
        Ok(())
    }

    async fn update_trigger_row_locked(
        connection: &Connection,
        trigger: &Trigger,
    ) -> Result<(), StoreError> {
        let trigger_json = serde_json::to_string(trigger)?;
        let next_eval_text = trigger
            .next_eval_at
            .map(|dt| truncate_to_seconds(dt).to_rfc3339_opts(SecondsFormat::Secs, true));
        let updated_text =
            truncate_to_seconds(trigger.updated_at).to_rfc3339_opts(SecondsFormat::Secs, true);

        connection
            .execute(
                "UPDATE triggers SET
                    state = ?1,
                    trigger_json = ?2,
                    next_eval_at = ?3,
                    updated_at = ?4
                 WHERE trigger_id = ?5",
                [
                    Value::Text(trigger.state.kind_str().to_owned()),
                    Value::Text(trigger_json),
                    optional_text(next_eval_text.as_deref()),
                    Value::Text(updated_text),
                    Value::Text(trigger.trigger_id.as_str().to_owned()),
                ],
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn fetch_trigger_locked(
        connection: &Connection,
        trigger_id: &TriggerId,
    ) -> Result<Trigger, StoreError> {
        let mut rows = connection
            .query(
                "SELECT trigger_json FROM triggers WHERE trigger_id = ?1",
                [Value::Text(trigger_id.as_str().to_owned())],
            )
            .await?;
        let Some(row) = rows.next().await? else {
            return Err(StoreError::NotFound(format!("no trigger `{trigger_id}`")));
        };
        Ok(serde_json::from_str(&row.get::<String>(0)?)?)
    }

    async fn fetch_trigger_events_locked(
        connection: &Connection,
        trigger_id: &TriggerId,
    ) -> Result<Vec<AttentionEventRecord>, StoreError> {
        let mut rows = connection
            .query(
                "SELECT event_json FROM attention_events
                 WHERE trigger_id = ?1
                 ORDER BY created_at DESC, event_id DESC",
                [Value::Text(trigger_id.as_str().to_owned())],
            )
            .await?;
        let mut events: Vec<AttentionEvent> = Vec::new();
        while let Some(row) = rows.next().await? {
            events.push(serde_json::from_str(&row.get::<String>(0)?)?);
        }
        drop(rows);
        Self::attach_delivery_attempts_locked(connection, events).await
    }

    async fn attach_delivery_attempts_locked(
        connection: &Connection,
        events: Vec<AttentionEvent>,
    ) -> Result<Vec<AttentionEventRecord>, StoreError> {
        let mut records = Vec::with_capacity(events.len());
        for event in events {
            let mut attempt_rows = connection
                .query(
                    "SELECT attempt_id, event_id, channel_name, status, error_message, attempted_at
                     FROM delivery_attempts
                     WHERE event_id = ?1
                     ORDER BY attempt_id ASC",
                    [Value::Text(event.event_id.clone())],
                )
                .await?;
            let mut attempts = Vec::new();
            while let Some(att_row) = attempt_rows.next().await? {
                attempts.push(decode_delivery_attempt(&att_row)?);
            }
            records.push(AttentionEventRecord { event, attempts });
        }
        Ok(records)
    }

    async fn insert_attention_event_if_absent_locked(
        connection: &Connection,
        event: &AttentionEvent,
    ) -> Result<bool, StoreError> {
        let mut existing = connection
            .query(
                "SELECT 1 FROM attention_events WHERE event_id = ?1",
                [Value::Text(event.event_id.clone())],
            )
            .await?;
        if existing.next().await?.is_some() {
            return Ok(false);
        }
        drop(existing);

        let event_json = serde_json::to_string(event)?;
        let created_text =
            truncate_to_seconds(event.created_at).to_rfc3339_opts(SecondsFormat::Secs, true);
        connection
            .execute(
                "INSERT INTO attention_events (event_id, trigger_id, event_json, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                [
                    Value::Text(event.event_id.clone()),
                    Value::Text(event.trigger_id.as_str().to_owned()),
                    Value::Text(event_json),
                    Value::Text(created_text),
                ],
            )
            .await?;
        Ok(true)
    }

    async fn last_attention_event_at_locked(
        connection: &Connection,
        trigger_id: &TriggerId,
    ) -> Result<Option<DateTime<Utc>>, StoreError> {
        let mut rows = connection
            .query(
                "SELECT created_at FROM attention_events
                 WHERE trigger_id = ?1
                 ORDER BY created_at DESC
                 LIMIT 1",
                [Value::Text(trigger_id.as_str().to_owned())],
            )
            .await?;
        let Some(row) = rows.next().await? else {
            return Ok(None);
        };
        let raw: String = row.get(0)?;
        Ok(Some(parse_rfc3339_utc(&raw, "created_at")?))
    }

    async fn channel_attempt_status_locked(
        connection: &Connection,
        event_id: &str,
        channel_name: &str,
    ) -> Result<(bool, u32), StoreError> {
        let mut rows = connection
            .query(
                "SELECT status FROM delivery_attempts
                 WHERE event_id = ?1 AND channel_name = ?2
                 ORDER BY attempt_id ASC",
                [
                    Value::Text(event_id.to_owned()),
                    Value::Text(channel_name.to_owned()),
                ],
            )
            .await?;
        let mut resolved = false;
        let mut attempts = 0u32;
        while let Some(row) = rows.next().await? {
            let status: AttemptStatus = row.get::<String>(0)?.parse()?;
            attempts = attempts.saturating_add(1);
            if matches!(status, AttemptStatus::Sent | AttemptStatus::Abandoned) {
                resolved = true;
            }
        }
        Ok((resolved, attempts))
    }

    async fn evaluate_threshold_query_locked(
        connection: &Connection,
        query: &QuerySpec,
    ) -> Result<Option<f64>, StoreError> {
        let result = Self::query_tables_locked(connection, query).await?;
        let Some(first_row) = result.rows.first() else {
            return Ok(match query.select.first() {
                Some(SelectExpr::Sum { .. } | SelectExpr::Count { .. }) => Some(0.0),
                _ => None,
            });
        };
        let Some(col_info) = result.columns.first() else {
            return Ok(None);
        };
        let Some(raw_val) = first_row.get(&col_info.name) else {
            return Ok(None);
        };
        match raw_val {
            JsonValue::Number(num) => Ok(num.as_f64()),
            JsonValue::Object(map) => Ok(map.get("amount").and_then(JsonValue::as_f64)),
            JsonValue::Null => Ok(match query.select.first() {
                Some(SelectExpr::Sum { .. } | SelectExpr::Count { .. }) => Some(0.0),
                _ => None,
            }),
            _ => Ok(None),
        }
    }

    async fn latest_entity_activity_locked(
        connection: &Connection,
        entity_id: &EntryId,
        check_tables: &[TableSlug],
    ) -> Result<Option<DateTime<Utc>>, StoreError> {
        let mut latest: Option<DateTime<Utc>> = None;

        // 1. The entity's own updated_at.
        let mut entry_rows = connection
            .query(
                "SELECT updated_at FROM entries WHERE entry_id = ?1 AND status != 'archived'",
                [Value::Text(entity_id.as_str().to_owned())],
            )
            .await?;
        if let Some(row) = entry_rows.next().await? {
            let ts = parse_rfc3339_utc(&row.get::<String>(0)?, "updated_at")?;
            latest = latest_time(latest, Some(ts));
        }
        drop(entry_rows);

        // 2. Any non-archived note/entry linking to entity_id.
        let mut link_rows = connection
            .query(
                "SELECT e.updated_at
                 FROM entries e
                 JOIN entry_links l ON l.source_id = e.entry_id
                 WHERE l.target_id = ?1 AND e.status != 'archived'",
                [Value::Text(entity_id.as_str().to_owned())],
            )
            .await?;
        while let Some(row) = link_rows.next().await? {
            let ts = parse_rfc3339_utc(&row.get::<String>(0)?, "updated_at")?;
            latest = latest_time(latest, Some(ts));
        }
        drop(link_rows);

        // 3. Active table rows referencing entity_id (optionally filtered by check_tables).
        let mut ref_rows = connection
            .query(
                "SELECT DISTINCT r.source_table, r.source_row_id
                 FROM table_refs r
                 JOIN table_schemas s ON s.table_slug = r.source_table
                 WHERE r.target_kind = 'entity'
                   AND r.target_id = ?1
                   AND r.source_status = 'active'
                   AND s.status = 'active'",
                [Value::Text(entity_id.as_str().to_owned())],
            )
            .await?;
        let mut by_table: BTreeMap<TableSlug, Vec<RowId>> = BTreeMap::new();
        while let Some(row) = ref_rows.next().await? {
            let table_slug = TableSlug::new(&row.get::<String>(0)?)?;
            if !check_tables.is_empty() && !check_tables.contains(&table_slug) {
                continue;
            }
            let row_id = RowId::new(&row.get::<String>(1)?)?;
            by_table.entry(table_slug).or_default().push(row_id);
        }
        drop(ref_rows);

        for (table_slug, row_ids) in by_table {
            let placeholders: Vec<String> =
                (1..=row_ids.len()).map(|idx| format!("?{idx}")).collect();
            let sql = format!(
                "SELECT \"_updated_at\" FROM {} WHERE \"_status\" = 'active' AND \"_row_id\" IN ({})",
                table_slug.quoted_sql_table_name(),
                placeholders.join(", ")
            );
            let params: Vec<Value> = row_ids
                .into_iter()
                .map(|id| Value::Text(id.as_str().to_owned()))
                .collect();
            let mut tbl_rows = connection.query(&sql, params).await?;
            while let Some(row) = tbl_rows.next().await? {
                let ts = parse_rfc3339_utc(&row.get::<String>(0)?, "_updated_at")?;
                latest = latest_time(latest, Some(ts));
            }
        }

        Ok(latest)
    }
}

fn build_attention_event(
    trigger: &Trigger,
    slot: String,
    metric_value: Option<f64>,
    now: DateTime<Utc>,
) -> AttentionEvent {
    let event_id = deterministic_attention_event_id(&trigger.trigger_id, &slot);
    AttentionEvent {
        event_id,
        trigger_id: trigger.trigger_id.clone(),
        title: trigger.title.clone(),
        body: trigger.body.clone(),
        condition_kind: trigger.condition.kind(),
        delivery_mode: trigger.delivery_mode,
        slot,
        context_entity_id: trigger.context_entity_id.clone(),
        linked_entities: trigger.linked_entities.clone(),
        linked_row: trigger.linked_row.clone(),
        metric_value,
        digest_events: Vec::new(),
        fired_at: now,
        created_at: now,
    }
}

fn extract_row_date(
    row: &TableRow,
    date_column: &mnemosyne_core::ColumnName,
    tz: Tz,
) -> Option<NaiveDate> {
    match row.cells.get(date_column) {
        Some(CellValue::Date(date)) => Some(*date),
        Some(CellValue::DateTime(dt)) => Some(dt.with_timezone(&tz).date_naive()),
        _ => None,
    }
}

fn trigger_matches_entity(trigger: &Trigger, entity_id: &EntryId) -> bool {
    if trigger.context_entity_id.as_ref() == Some(entity_id) {
        return true;
    }
    if trigger.linked_entities.contains(entity_id) {
        return true;
    }
    match &trigger.condition {
        TriggerCondition::Context { entity_id: eid, .. }
        | TriggerCondition::Drift { entity_id: eid, .. } => eid == entity_id,
        _ => false,
    }
}

fn earliest_time(
    left: Option<DateTime<Utc>>,
    right: Option<DateTime<Utc>>,
) -> Option<DateTime<Utc>> {
    match (left, right) {
        (Some(l), Some(r)) => Some(l.min(r)),
        (Some(t), None) | (None, Some(t)) => Some(t),
        (None, None) => None,
    }
}

fn latest_time(left: Option<DateTime<Utc>>, right: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    match (left, right) {
        (Some(l), Some(r)) => Some(l.max(r)),
        (Some(t), None) | (None, Some(t)) => Some(t),
        (None, None) => None,
    }
}

fn decode_delivery_attempt(row: &Row) -> Result<TriggerDeliveryAttempt, StoreError> {
    let attempt_id: i64 = row.get(0)?;
    let event_id: String = row.get(1)?;
    let channel_name: String = row.get(2)?;
    let status: AttemptStatus = row.get::<String>(3)?.parse()?;
    let error_message: Option<String> = row.get(4)?;
    let attempted_at = parse_rfc3339_utc(&row.get::<String>(5)?, "attempted_at")?;
    Ok(TriggerDeliveryAttempt {
        attempt_id,
        event_id,
        channel_name,
        status,
        error_message,
        attempted_at,
    })
}
