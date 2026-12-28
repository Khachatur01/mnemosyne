use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, SecondsFormat, Utc};
use mnemosyne_core::{AttachmentRef, EntryId, LifecycleStatus};
use mnemosyne_tables::{
    AlterTableOp, CellValue, ColumnDef, ColumnName, ColumnType, CurrencyCode, ProjectedValueKind,
    QuerySpec, RowId, RowStatus, SqlValue, TableCatalog, TableRow, TableSchema, TableSlug,
    TableStatus, parse_and_validate_row_cells, validate_typed_row_cells,
};
use serde_json::{Map, Number, Value as JsonValue};
use turso::{Connection, Row, Value};

use crate::error::StoreError;
use crate::memory::{MemoryStore, optional_text, truncate_to_seconds};
use crate::model::{
    ArchiveRowMode, ArchiveRowReport, DossierBacklinkedNote, DossierTableSlice, EntityDossier,
    QueryColumnInfo, TableQueryResult, TableRecord, TableRefLocation,
};

/// Generates a new canonical `row_<26-char-ulid>` identifier.
pub fn new_row_id() -> Result<RowId, StoreError> {
    let timestamp_ms = Utc::now().timestamp_millis().max(0) as u64;
    let mut random = [0u8; 10];
    getrandom::fill(&mut random).map_err(|error| StoreError::Random(error.to_string()))?;
    Ok(RowId::from_parts(timestamp_ms, random))
}

impl MemoryStore {
    pub async fn create_table(&self, schema: TableSchema) -> Result<TableRecord, StoreError> {
        schema.validate()?;
        let now = truncate_to_seconds(Utc::now());
        let now_text = now.to_rfc3339_opts(SecondsFormat::Secs, true);
        let schema_json = serde_json::to_string(&schema)?;
        let physical_name = schema.slug.sql_table_name();

        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            let existing = Self::load_all_table_records_locked(&connection).await?;
            if existing
                .iter()
                .any(|record| record.schema.slug == schema.slug)
            {
                return Err(StoreError::AlreadyExists(format!(
                    "table `{}` already exists",
                    schema.slug
                )));
            }
            if existing
                .iter()
                .any(|record| record.schema.slug.sql_table_name() == physical_name)
            {
                return Err(StoreError::AlreadyExists(format!(
                    "table `{}` collides with existing physical table `{physical_name}`",
                    schema.slug
                )));
            }

            // Verify any RowRef target_table exists and is active (or self-referential).
            for col in &schema.columns {
                if let ColumnType::RowRef { target_table } = &col.column_type
                    && target_table != &schema.slug
                {
                    let target = existing
                        .iter()
                        .find(|rec| &rec.schema.slug == target_table)
                        .ok_or_else(|| {
                            StoreError::InvalidInput(format!(
                                "column `{}` references unknown table `{target_table}`",
                                col.name
                            ))
                        })?;
                    if target.schema.status == TableStatus::Archived {
                        return Err(StoreError::InvalidInput(format!(
                            "column `{}` references archived table `{target_table}`",
                            col.name
                        )));
                    }
                }
            }

            connection
                .execute(
                    "INSERT INTO table_schemas (
                        table_slug, title, description, sensitive, review_policy,
                        schema_json, status, created_at, updated_at
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    [
                        Value::Text(schema.slug.as_str().to_owned()),
                        Value::Text(schema.title.as_str().to_owned()),
                        Value::Text(schema.description.clone()),
                        Value::Integer(i64::from(schema.sensitive)),
                        Value::Text(schema.review_policy.as_str().to_owned()),
                        Value::Text(schema_json),
                        Value::Text(schema.status.as_str().to_owned()),
                        Value::Text(now_text.clone()),
                        Value::Text(now_text),
                    ],
                )
                .await?;

            let mut col_defs = vec![
                "\"_row_id\" TEXT PRIMARY KEY".to_owned(),
                "\"_status\" TEXT NOT NULL".to_owned(),
                "\"_created_at\" TEXT NOT NULL".to_owned(),
                "\"_updated_at\" TEXT NOT NULL".to_owned(),
                "\"_source\" TEXT".to_owned(),
            ];
            for col in &schema.columns {
                col_defs.push(format!(
                    "{} {}",
                    col.name.sql_ident(),
                    col.column_type.sql_affinity()
                ));
                if matches!(col.column_type, ColumnType::Money { .. }) {
                    col_defs.push(format!("{} TEXT", col.name.currency_sql_ident()));
                }
            }

            let create_sql = format!(
                "CREATE TABLE {} ({})",
                schema.slug.quoted_sql_table_name(),
                col_defs.join(", ")
            );
            connection.execute(&create_sql, ()).await?;

            let status_idx = format!(
                "CREATE INDEX IF NOT EXISTS \"idx_{physical_name}__status\" ON {} (\"_status\")",
                schema.slug.quoted_sql_table_name()
            );
            connection.execute(&status_idx, ()).await?;

            for col in &schema.columns {
                if col.column_type.should_index() {
                    let idx_sql = index_create_sql(&schema.slug, &col.name);
                    connection.execute(&idx_sql, ()).await?;
                }
            }

            Ok(TableRecord {
                schema,
                created_at: now,
                updated_at: now,
            })
        })
        .await
    }

    pub async fn list_tables(
        &self,
        include_archived: bool,
    ) -> Result<Vec<TableRecord>, StoreError> {
        let connection = self.connection.lock().await;
        let records = Self::load_all_table_records_locked(&connection).await?;
        Ok(records
            .into_iter()
            .filter(|record| include_archived || record.schema.status == TableStatus::Active)
            .collect())
    }

    pub async fn get_table(&self, slug: &TableSlug) -> Result<TableRecord, StoreError> {
        let connection = self.connection.lock().await;
        Self::fetch_table_locked(&connection, slug).await
    }

    pub async fn alter_table(
        &self,
        slug: &TableSlug,
        ops: Vec<AlterTableOp>,
    ) -> Result<TableRecord, StoreError> {
        if ops.is_empty() {
            return Err(StoreError::InvalidInput(
                "alter_table requires at least one operation".to_owned(),
            ));
        }

        let now = truncate_to_seconds(Utc::now());
        let now_text = now.to_rfc3339_opts(SecondsFormat::Secs, true);
        let connection = self.connection.lock().await;

        Self::in_transaction(&connection, async {
            let mut record = Self::fetch_table_locked(&connection, slug).await?;
            if record.schema.status == TableStatus::Archived {
                return Err(StoreError::Conflict(format!(
                    "cannot alter archived table `{slug}`"
                )));
            }

            for op in ops {
                match op {
                    AlterTableOp::AddColumn { column, backfill } => {
                        if record.schema.column(&column.name).is_some() {
                            return Err(StoreError::AlreadyExists(format!(
                                "column `{}` already exists on table `{slug}`",
                                column.name
                            )));
                        }
                        column.validate()?;

                        if let ColumnType::RowRef { target_table } = &column.column_type
                            && target_table != slug
                        {
                            let target = Self::fetch_table_locked(&connection, target_table).await?;
                            if target.schema.status == TableStatus::Archived {
                                return Err(StoreError::InvalidInput(format!(
                                    "column `{}` references archived table `{target_table}`",
                                    column.name
                                )));
                            }
                        }

                        let raw_backfill = backfill
                            .as_ref()
                            .filter(|v| !v.is_null())
                            .or_else(|| column.default_value.as_ref().filter(|v| !v.is_null()));

                        let backfill_cell = match raw_backfill {
                            Some(val) => CellValue::from_json(&column, val)?,
                            None => None,
                        };
                        if column.required && !column.deprecated && backfill_cell.is_none() {
                            return Err(StoreError::InvalidInput(format!(
                                "adding required column `{}` requires a non-null `backfill` or `default_value`",
                                column.name
                            )));
                        }
                        if let Some(ref cell) = backfill_cell {
                            let single = BTreeMap::from([(column.name.clone(), cell.clone())]);
                            let mut temp_schema = record.schema.clone();
                            temp_schema.columns.push(column.clone());
                            Self::validate_cell_references_locked(&connection, &temp_schema, &single)
                                .await?;
                        }

                        let add_sql = format!(
                            "ALTER TABLE {} ADD COLUMN {} {}",
                            slug.quoted_sql_table_name(),
                            column.name.sql_ident(),
                            column.column_type.sql_affinity()
                        );
                        connection.execute(&add_sql, ()).await?;

                        if matches!(column.column_type, ColumnType::Money { .. }) {
                            let add_curr_sql = format!(
                                "ALTER TABLE {} ADD COLUMN {} TEXT",
                                slug.quoted_sql_table_name(),
                                column.name.currency_sql_ident()
                            );
                            connection.execute(&add_curr_sql, ()).await?;
                        }

                        if let Some(ref cell) = backfill_cell {
                            match cell {
                                CellValue::Money { amount, currency } => {
                                    let update_sql = format!(
                                        "UPDATE {} SET {} = ?1, {} = ?2, \"_updated_at\" = ?3",
                                        slug.quoted_sql_table_name(),
                                        column.name.sql_ident(),
                                        column.name.currency_sql_ident()
                                    );
                                    connection
                                        .execute(
                                            &update_sql,
                                            [
                                                Value::Real(*amount),
                                                Value::Text(currency.as_str().to_owned()),
                                                Value::Text(now_text.clone()),
                                            ],
                                        )
                                        .await?;
                                }
                                other => {
                                    let update_sql = format!(
                                        "UPDATE {} SET {} = ?1, \"_updated_at\" = ?2",
                                        slug.quoted_sql_table_name(),
                                        column.name.sql_ident()
                                    );
                                    connection
                                        .execute(
                                            &update_sql,
                                            [
                                                cell_to_turso_value(other),
                                                Value::Text(now_text.clone()),
                                            ],
                                        )
                                        .await?;
                                }
                            }

                            // Sync table_refs for backfilled EntityRef / MultiEntityRef / RowRef.
                            let mut existing_rows = connection
                                .query(
                                    &format!(
                                        "SELECT \"_row_id\", \"_status\" FROM {}",
                                        slug.quoted_sql_table_name()
                                    ),
                                    (),
                                )
                                .await?;
                            let mut targets = Vec::new();
                            while let Some(row) = existing_rows.next().await? {
                                targets.push((row.get::<String>(0)?, row.get::<String>(1)?));
                            }
                            drop(existing_rows);

                            for (row_id_str, status_str) in targets {
                                Self::insert_cell_table_refs_locked(
                                    &connection,
                                    slug,
                                    &row_id_str,
                                    &status_str,
                                    &column,
                                    cell,
                                )
                                .await?;
                            }
                        }

                        if column.column_type.should_index() {
                            connection
                                .execute(&index_create_sql(slug, &column.name), ())
                                .await?;
                        }

                        record.schema.columns.push(column);
                    }
                    AlterTableOp::RenameColumn { from, to } => {
                        let Some(col_idx) =
                            record.schema.columns.iter().position(|c| c.name == from)
                        else {
                            return Err(StoreError::NotFound(format!(
                                "column `{from}` does not exist on table `{slug}`"
                            )));
                        };
                        if record.schema.column(&to).is_some() {
                            return Err(StoreError::AlreadyExists(format!(
                                "column `{to}` already exists on table `{slug}`"
                            )));
                        }

                        let was_indexed = record.schema.columns[col_idx].column_type.should_index();
                        let is_money = matches!(
                            record.schema.columns[col_idx].column_type,
                            ColumnType::Money { .. }
                        );

                        if was_indexed {
                            connection
                                .execute(&index_drop_sql(slug, &from), ())
                                .await?;
                        }

                        let rename_sql = format!(
                            "ALTER TABLE {} RENAME COLUMN {} TO {}",
                            slug.quoted_sql_table_name(),
                            from.sql_ident(),
                            to.sql_ident()
                        );
                        connection.execute(&rename_sql, ()).await?;

                        if is_money {
                            let rename_curr_sql = format!(
                                "ALTER TABLE {} RENAME COLUMN {} TO {}",
                                slug.quoted_sql_table_name(),
                                from.currency_sql_ident(),
                                to.currency_sql_ident()
                            );
                            connection.execute(&rename_curr_sql, ()).await?;
                        }

                        if was_indexed {
                            connection
                                .execute(&index_create_sql(slug, &to), ())
                                .await?;
                        }

                        connection
                            .execute(
                                "UPDATE table_refs SET source_column = ?1
                                 WHERE source_table = ?2 AND source_column = ?3",
                                [
                                    Value::Text(to.as_str().to_owned()),
                                    Value::Text(slug.as_str().to_owned()),
                                    Value::Text(from.as_str().to_owned()),
                                ],
                            )
                            .await?;

                        record.schema.columns[col_idx].name = to;
                    }
                    AlterTableOp::DeprecateColumn { column } => {
                        let Some(col_def) = record
                            .schema
                            .columns
                            .iter_mut()
                            .find(|c| c.name == column)
                        else {
                            return Err(StoreError::NotFound(format!(
                                "column `{column}` does not exist on table `{slug}`"
                            )));
                        };
                        col_def.deprecated = true;
                        col_def.required = false;
                    }
                    AlterTableOp::DropColumn {
                        column,
                        allow_data_loss,
                    } => {
                        if !allow_data_loss {
                            return Err(StoreError::InvalidInput(format!(
                                "dropping column `{column}` requires `allow_data_loss: true`"
                            )));
                        }
                        let Some(col_idx) =
                            record.schema.columns.iter().position(|c| c.name == column)
                        else {
                            return Err(StoreError::NotFound(format!(
                                "column `{column}` does not exist on table `{slug}`"
                            )));
                        };
                        if record.schema.columns.len() <= 1 {
                            return Err(StoreError::InvalidInput(format!(
                                "cannot drop the last column `{column}` of table `{slug}`"
                            )));
                        }

                        let was_indexed = record.schema.columns[col_idx].column_type.should_index();
                        let is_money = matches!(
                            record.schema.columns[col_idx].column_type,
                            ColumnType::Money { .. }
                        );

                        if was_indexed {
                            connection
                                .execute(&index_drop_sql(slug, &column), ())
                                .await?;
                        }

                        let drop_sql = format!(
                            "ALTER TABLE {} DROP COLUMN {}",
                            slug.quoted_sql_table_name(),
                            column.sql_ident()
                        );
                        connection.execute(&drop_sql, ()).await?;

                        if is_money {
                            let drop_curr_sql = format!(
                                "ALTER TABLE {} DROP COLUMN {}",
                                slug.quoted_sql_table_name(),
                                column.currency_sql_ident()
                            );
                            connection.execute(&drop_curr_sql, ()).await?;
                        }

                        connection
                            .execute(
                                "DELETE FROM table_refs
                                 WHERE source_table = ?1 AND source_column = ?2",
                                [
                                    Value::Text(slug.as_str().to_owned()),
                                    Value::Text(column.as_str().to_owned()),
                                ],
                            )
                            .await?;

                        record.schema.columns.remove(col_idx);
                    }
                    AlterTableOp::UpdateMetadata {
                        title,
                        description,
                        sensitive,
                        review_policy,
                    } => {
                        if let Some(title) = title {
                            record.schema.title = title;
                        }
                        if let Some(description) = description {
                            record.schema.description = description;
                        }
                        if let Some(sensitive) = sensitive {
                            record.schema.sensitive = sensitive;
                        }
                        if let Some(review_policy) = review_policy {
                            record.schema.review_policy = review_policy;
                        }
                    }
                }
            }

            record.schema.validate()?;
            let schema_json = serde_json::to_string(&record.schema)?;
            connection
                .execute(
                    "UPDATE table_schemas SET
                        title = ?1,
                        description = ?2,
                        sensitive = ?3,
                        review_policy = ?4,
                        schema_json = ?5,
                        updated_at = ?6
                     WHERE table_slug = ?7",
                    [
                        Value::Text(record.schema.title.as_str().to_owned()),
                        Value::Text(record.schema.description.clone()),
                        Value::Integer(i64::from(record.schema.sensitive)),
                        Value::Text(record.schema.review_policy.as_str().to_owned()),
                        Value::Text(schema_json),
                        Value::Text(now_text),
                        Value::Text(slug.as_str().to_owned()),
                    ],
                )
                .await?;
            record.updated_at = now;
            Ok(record)
        })
        .await
    }

    pub async fn archive_table(&self, slug: &TableSlug) -> Result<TableRecord, StoreError> {
        let now = truncate_to_seconds(Utc::now());
        let now_text = now.to_rfc3339_opts(SecondsFormat::Secs, true);
        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            let mut record = Self::fetch_table_locked(&connection, slug).await?;
            if record.schema.status == TableStatus::Archived {
                return Ok(record);
            }
            record.schema.status = TableStatus::Archived;
            record.updated_at = now;
            let schema_json = serde_json::to_string(&record.schema)?;
            connection
                .execute(
                    "UPDATE table_schemas SET status = 'archived', schema_json = ?1, updated_at = ?2
                     WHERE table_slug = ?3",
                    [
                        Value::Text(schema_json),
                        Value::Text(now_text),
                        Value::Text(slug.as_str().to_owned()),
                    ],
                )
                .await?;
            Ok(record)
        })
        .await
    }

    pub async fn insert_row(
        &self,
        slug: &TableSlug,
        raw_cells: BTreeMap<ColumnName, JsonValue>,
        source: Option<&str>,
    ) -> Result<TableRow, StoreError> {
        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            Self::insert_row_locked(&connection, slug, raw_cells, source).await
        })
        .await
    }

    pub(crate) async fn insert_row_locked(
        connection: &Connection,
        slug: &TableSlug,
        raw_cells: BTreeMap<ColumnName, JsonValue>,
        source: Option<&str>,
    ) -> Result<TableRow, StoreError> {
        let row_id = new_row_id()?;
        let now = truncate_to_seconds(Utc::now());
        let now_text = now.to_rfc3339_opts(SecondsFormat::Secs, true);
        let clean_source = source
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let table = Self::fetch_table_locked(connection, slug).await?;
        if table.schema.status == TableStatus::Archived {
            return Err(StoreError::Conflict(format!(
                "cannot insert into archived table `{slug}`"
            )));
        }
        let cells = parse_and_validate_row_cells(&table.schema, &raw_cells)?;
        Self::validate_cell_references_locked(connection, &table.schema, &cells).await?;

        let mut col_names = vec![
            "\"_row_id\"".to_owned(),
            "\"_status\"".to_owned(),
            "\"_created_at\"".to_owned(),
            "\"_updated_at\"".to_owned(),
            "\"_source\"".to_owned(),
        ];
        let mut params = vec![
            Value::Text(row_id.as_str().to_owned()),
            Value::Text(RowStatus::Active.as_str().to_owned()),
            Value::Text(now_text.clone()),
            Value::Text(now_text),
            optional_text(clean_source.as_deref()),
        ];

        for col_def in &table.schema.columns {
            if let Some(cell) = cells.get(&col_def.name) {
                col_names.push(col_def.name.sql_ident());
                params.push(cell_to_turso_value(cell));
                if let CellValue::Money { currency, .. } = cell {
                    col_names.push(col_def.name.currency_sql_ident());
                    params.push(Value::Text(currency.as_str().to_owned()));
                }
            }
        }

        let placeholders: Vec<String> = (1..=params.len()).map(|i| format!("?{i}")).collect();
        let insert_sql = format!(
            "INSERT INTO {} ({}) VALUES ({})",
            slug.quoted_sql_table_name(),
            col_names.join(", "),
            placeholders.join(", ")
        );
        connection.execute(&insert_sql, params).await?;

        Self::sync_row_table_refs_locked(
            connection,
            &table.schema,
            &row_id,
            RowStatus::Active,
            &cells,
        )
        .await?;

        Ok(TableRow {
            row_id,
            table_slug: slug.clone(),
            status: RowStatus::Active,
            cells,
            source: clean_source,
            created_at: now,
            updated_at: now,
        })
    }

    pub async fn get_row(&self, slug: &TableSlug, row_id: &RowId) -> Result<TableRow, StoreError> {
        let connection = self.connection.lock().await;
        let table = Self::fetch_table_locked(&connection, slug).await?;
        Self::fetch_row_locked(&connection, &table.schema, row_id).await
    }

    pub async fn update_row(
        &self,
        slug: &TableSlug,
        row_id: &RowId,
        patch: BTreeMap<ColumnName, Option<JsonValue>>,
        source_patch: Option<Option<&str>>,
    ) -> Result<TableRow, StoreError> {
        let connection = self.connection.lock().await;
        Self::in_transaction(&connection, async {
            Self::update_row_locked(&connection, slug, row_id, patch, source_patch).await
        })
        .await
    }

    pub(crate) async fn update_row_locked(
        connection: &Connection,
        slug: &TableSlug,
        row_id: &RowId,
        patch: BTreeMap<ColumnName, Option<JsonValue>>,
        source_patch: Option<Option<&str>>,
    ) -> Result<TableRow, StoreError> {
        if patch.is_empty() && source_patch.is_none() {
            return Err(StoreError::InvalidInput(
                "row update requires at least one cell or source change".to_owned(),
            ));
        }

        let now = truncate_to_seconds(Utc::now());

        let table = Self::fetch_table_locked(connection, slug).await?;
        if table.schema.status == TableStatus::Archived {
            return Err(StoreError::Conflict(format!(
                "cannot update row in archived table `{slug}`"
            )));
        }
        let current = Self::fetch_row_locked(connection, &table.schema, row_id).await?;
        if current.status == RowStatus::Archived {
            return Err(StoreError::Conflict(format!(
                "cannot update archived row `{row_id}` in table `{slug}`"
            )));
        }

        let mut next_cells = current.cells.clone();
        let mut changed_ref_cells = BTreeMap::new();
        for (col_name, maybe_json) in patch {
            let Some(col_def) = table.schema.column(&col_name) else {
                return Err(StoreError::InvalidInput(format!(
                    "unknown column `{col_name}` on table `{slug}`"
                )));
            };
            match maybe_json {
                Some(raw_val) if !raw_val.is_null() => {
                    let Some(cell) = CellValue::from_json(col_def, &raw_val)? else {
                        continue;
                    };
                    if matches!(
                        col_def.column_type,
                        ColumnType::EntityRef { .. }
                            | ColumnType::MultiEntityRef { .. }
                            | ColumnType::RowRef { .. }
                    ) {
                        changed_ref_cells.insert(col_name.clone(), cell.clone());
                    }
                    next_cells.insert(col_name, cell);
                }
                _ => {
                    next_cells.remove(&col_name);
                }
            }
        }

        validate_typed_row_cells(&table.schema, &next_cells)?;
        if !changed_ref_cells.is_empty() {
            Self::validate_cell_references_locked(connection, &table.schema, &changed_ref_cells)
                .await?;
        }

        let next_source = match source_patch {
            Some(maybe_src) => maybe_src
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            None => current.source.clone(),
        };

        let restored = TableRow {
            row_id: current.row_id,
            table_slug: slug.clone(),
            status: current.status,
            cells: next_cells,
            source: next_source,
            created_at: current.created_at,
            updated_at: now,
        };
        Self::write_row_state_locked(connection, &table.schema, &restored).await?;
        Ok(restored)
    }

    pub(crate) async fn write_row_state_locked(
        connection: &Connection,
        schema: &TableSchema,
        row: &TableRow,
    ) -> Result<(), StoreError> {
        let updated_text = row.updated_at.to_rfc3339_opts(SecondsFormat::Secs, true);
        let mut set_clauses = vec![
            "\"_status\" = ?1".to_owned(),
            "\"_updated_at\" = ?2".to_owned(),
            "\"_source\" = ?3".to_owned(),
        ];
        let mut params = vec![
            Value::Text(row.status.as_str().to_owned()),
            Value::Text(updated_text),
            optional_text(row.source.as_deref()),
        ];

        for col_def in &schema.columns {
            let col_idx = params.len() + 1;
            match row.cells.get(&col_def.name) {
                Some(cell) => {
                    set_clauses.push(format!("{} = ?{col_idx}", col_def.name.sql_ident()));
                    params.push(cell_to_turso_value(cell));
                    if let CellValue::Money { currency, .. } = cell {
                        let curr_idx = params.len() + 1;
                        set_clauses.push(format!(
                            "{} = ?{curr_idx}",
                            col_def.name.currency_sql_ident()
                        ));
                        params.push(Value::Text(currency.as_str().to_owned()));
                    }
                }
                None => {
                    set_clauses.push(format!("{} = ?{col_idx}", col_def.name.sql_ident()));
                    params.push(Value::Null);
                    if matches!(col_def.column_type, ColumnType::Money { .. }) {
                        let curr_idx = params.len() + 1;
                        set_clauses.push(format!(
                            "{} = ?{curr_idx}",
                            col_def.name.currency_sql_ident()
                        ));
                        params.push(Value::Null);
                    }
                }
            }
        }

        let row_id_idx = params.len() + 1;
        params.push(Value::Text(row.row_id.as_str().to_owned()));
        let update_sql = format!(
            "UPDATE {} SET {} WHERE \"_row_id\" = ?{row_id_idx}",
            schema.slug.quoted_sql_table_name(),
            set_clauses.join(", ")
        );
        connection.execute(&update_sql, params).await?;

        Self::sync_row_table_refs_locked(connection, schema, &row.row_id, row.status, &row.cells)
            .await?;
        Self::recompute_date_relative_triggers_locked(
            connection,
            &schema.slug,
            row,
            row.updated_at,
        )
        .await?;
        Ok(())
    }

    pub async fn archive_row(
        &self,
        slug: &TableSlug,
        row_id: &RowId,
        hard: bool,
        force: bool,
    ) -> Result<ArchiveRowReport, StoreError> {
        let now = truncate_to_seconds(Utc::now());
        let now_text = now.to_rfc3339_opts(SecondsFormat::Secs, true);
        let connection = self.connection.lock().await;

        Self::in_transaction(&connection, async {
            let table = Self::fetch_table_locked(&connection, slug).await?;
            let row = Self::fetch_row_locked(&connection, &table.schema, row_id).await?;

            let mut ref_rows = connection
                .query(
                    "SELECT source_table, source_row_id, source_column
                     FROM table_refs
                     WHERE target_kind = 'row' AND target_id = ?1 AND source_status = 'active'
                     ORDER BY source_table ASC, source_row_id ASC, source_column ASC",
                    [Value::Text(row_id.as_str().to_owned())],
                )
                .await?;
            let mut referencing_rows = Vec::new();
            while let Some(ref_row) = ref_rows.next().await? {
                referencing_rows.push(TableRefLocation {
                    source_table: TableSlug::new(&ref_row.get::<String>(0)?)?,
                    source_row_id: RowId::new(&ref_row.get::<String>(1)?)?,
                    source_column: ref_row.get(2)?,
                });
            }
            drop(ref_rows);

            if !hard {
                if row.status != RowStatus::Archived {
                    let sql = format!(
                        "UPDATE {} SET \"_status\" = 'archived', \"_updated_at\" = ?1 WHERE \"_row_id\" = ?2",
                        slug.quoted_sql_table_name()
                    );
                    connection
                        .execute(
                            &sql,
                            [
                                Value::Text(now_text),
                                Value::Text(row_id.as_str().to_owned()),
                            ],
                        )
                        .await?;
                    connection
                        .execute(
                            "UPDATE table_refs SET source_status = 'archived'
                             WHERE source_table = ?1 AND source_row_id = ?2",
                            [
                                Value::Text(slug.as_str().to_owned()),
                                Value::Text(row_id.as_str().to_owned()),
                            ],
                        )
                        .await?;
                    Self::clear_date_relative_triggers_for_row_locked(&connection, slug, row_id, now)
                        .await?;
                }
                return Ok(ArchiveRowReport {
                    table_slug: slug.clone(),
                    row_id: row_id.clone(),
                    mode: ArchiveRowMode::Archived,
                    referencing_rows,
                });
            }

            if !referencing_rows.is_empty() && !force {
                return Err(StoreError::Conflict(format!(
                    "row `{row_id}` is referenced by {} active table row(s); pass `force: true` to delete anyway",
                    referencing_rows.len()
                )));
            }

            connection
                .execute(
                    "DELETE FROM table_refs WHERE source_table = ?1 AND source_row_id = ?2",
                    [
                        Value::Text(slug.as_str().to_owned()),
                        Value::Text(row_id.as_str().to_owned()),
                    ],
                )
                .await?;
            let delete_sql = format!(
                "DELETE FROM {} WHERE \"_row_id\" = ?1",
                slug.quoted_sql_table_name()
            );
            connection
                .execute(&delete_sql, [Value::Text(row_id.as_str().to_owned())])
                .await?;
            Self::clear_date_relative_triggers_for_row_locked(&connection, slug, row_id, now)
                .await?;

            Ok(ArchiveRowReport {
                table_slug: slug.clone(),
                row_id: row_id.clone(),
                mode: ArchiveRowMode::HardDeleted,
                referencing_rows,
            })
        })
        .await
    }

    pub async fn query_tables(&self, spec: QuerySpec) -> Result<TableQueryResult, StoreError> {
        let connection = self.connection.lock().await;
        Self::query_tables_locked(&connection, &spec).await
    }

    /// Lists all rows in a relational table, ordered deterministically by creation time then row id.
    pub async fn list_table_rows(
        &self,
        slug: &TableSlug,
        include_archived: bool,
    ) -> Result<Vec<TableRow>, StoreError> {
        let connection = self.connection.lock().await;
        let record = Self::fetch_table_locked(&connection, slug).await?;
        let select_cols = select_columns_sql(&record.schema);
        let where_clause = if include_archived {
            ""
        } else {
            " WHERE \"_status\" != 'archived'"
        };
        let sql = format!(
            "SELECT {} FROM {}{} ORDER BY \"_created_at\" ASC, \"_row_id\" ASC",
            select_cols.join(", "),
            record.schema.slug.quoted_sql_table_name(),
            where_clause
        );
        let mut rows_cursor = connection.query(&sql, ()).await?;
        let mut result = Vec::new();
        while let Some(row) = rows_cursor.next().await? {
            result.push(decode_table_row(&row, &record.schema)?);
        }
        Ok(result)
    }

    pub(crate) async fn query_tables_locked(
        connection: &Connection,
        spec: &QuerySpec,
    ) -> Result<TableQueryResult, StoreError> {
        let records = Self::load_all_table_records_locked(connection).await?;
        let catalog = TableCatalog::new(records.into_iter().map(|record| record.schema));
        let compiled = spec.compile(&catalog)?;

        let params: Vec<Value> = compiled.params.iter().map(sql_value_to_turso).collect();
        let mut rows_cursor = connection.query(&compiled.sql, params).await?;
        let mut result_rows = Vec::new();
        while let Some(row) = rows_cursor.next().await? {
            let mut decoded = BTreeMap::new();
            let mut sql_idx = 0usize;
            for col in &compiled.columns {
                let value = decode_projected_column(&row, sql_idx, col.kind)?;
                decoded.insert(col.name.clone(), value);
                sql_idx += col.sql_columns;
            }
            result_rows.push(decoded);
        }

        let columns = compiled
            .columns
            .into_iter()
            .map(|col| QueryColumnInfo {
                name: col.name,
                kind: col.kind,
            })
            .collect();

        Ok(TableQueryResult {
            columns,
            rows: result_rows,
        })
    }

    pub async fn entity_dossier(&self, entry_id: &EntryId) -> Result<EntityDossier, StoreError> {
        let connection = self.connection.lock().await;
        let entry = Self::fetch_entry_locked(&connection, entry_id).await?;
        let (outgoing_links, backlinks) =
            Self::fetch_entry_links_locked(&connection, entry_id).await?;
        let field_history =
            Self::fetch_field_history_locked(&connection, entry_id, None, None).await?;

        let mut link_kinds_by_source: BTreeMap<EntryId, Vec<String>> = BTreeMap::new();
        for link in &backlinks {
            link_kinds_by_source
                .entry(link.source_id.clone())
                .or_default()
                .push(link.link_kind.clone());
        }
        let mut backlinked_notes = Vec::with_capacity(link_kinds_by_source.len());
        for (source_id, link_kinds) in link_kinds_by_source {
            let note_entry = Self::fetch_entry_locked(&connection, &source_id).await?;
            backlinked_notes.push(DossierBacklinkedNote {
                entry: note_entry,
                link_kinds,
            });
        }

        // Load distinct active (table, row_id) pairs referencing this entity via table_refs.
        let mut ref_rows = connection
            .query(
                "SELECT DISTINCT r.source_table, r.source_row_id
                 FROM table_refs r
                 JOIN table_schemas s ON s.table_slug = r.source_table
                 WHERE r.target_kind = 'entity'
                   AND r.target_id = ?1
                   AND r.source_status = 'active'
                   AND s.status = 'active'
                 ORDER BY r.source_table ASC, r.source_row_id ASC",
                [Value::Text(entry_id.as_str().to_owned())],
            )
            .await?;

        let mut row_ids_by_table: BTreeMap<TableSlug, Vec<RowId>> = BTreeMap::new();
        while let Some(ref_row) = ref_rows.next().await? {
            let table_slug = TableSlug::new(&ref_row.get::<String>(0)?)?;
            let row_id = RowId::new(&ref_row.get::<String>(1)?)?;
            row_ids_by_table.entry(table_slug).or_default().push(row_id);
        }
        drop(ref_rows);

        let mut table_slices = Vec::with_capacity(row_ids_by_table.len());
        for (table_slug, row_ids) in row_ids_by_table {
            let table = Self::fetch_table_locked(&connection, &table_slug).await?;
            let mut rows = Vec::with_capacity(row_ids.len());
            for row_id in row_ids {
                if let Ok(row) = Self::fetch_row_locked(&connection, &table.schema, &row_id).await
                    && row.status == RowStatus::Active
                {
                    rows.push(row);
                }
            }
            if !rows.is_empty() {
                table_slices.push(DossierTableSlice {
                    schema: table.schema,
                    rows,
                });
            }
        }

        Ok(EntityDossier {
            entry,
            outgoing_links,
            backlinks,
            field_history,
            backlinked_notes,
            table_slices,
        })
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    pub(crate) async fn load_all_table_records_locked(
        connection: &Connection,
    ) -> Result<Vec<TableRecord>, StoreError> {
        let mut rows = connection
            .query(
                "SELECT schema_json, status, created_at, updated_at
                 FROM table_schemas
                 ORDER BY table_slug ASC",
                (),
            )
            .await?;
        let mut records = Vec::new();
        while let Some(row) = rows.next().await? {
            records.push(decode_table_record(&row)?);
        }
        Ok(records)
    }

    pub(crate) async fn fetch_table_locked(
        connection: &Connection,
        slug: &TableSlug,
    ) -> Result<TableRecord, StoreError> {
        let mut rows = connection
            .query(
                "SELECT schema_json, status, created_at, updated_at
                 FROM table_schemas
                 WHERE table_slug = ?1",
                [Value::Text(slug.as_str().to_owned())],
            )
            .await?;
        let Some(row) = rows.next().await? else {
            return Err(StoreError::NotFound(format!("no table `{slug}`")));
        };
        decode_table_record(&row)
    }

    pub(crate) async fn fetch_row_locked(
        connection: &Connection,
        schema: &TableSchema,
        row_id: &RowId,
    ) -> Result<TableRow, StoreError> {
        let select_cols = select_columns_sql(schema);
        let sql = format!(
            "SELECT {} FROM {} WHERE \"_row_id\" = ?1",
            select_cols.join(", "),
            schema.slug.quoted_sql_table_name()
        );
        let mut rows = connection
            .query(&sql, [Value::Text(row_id.as_str().to_owned())])
            .await?;
        let Some(row) = rows.next().await? else {
            return Err(StoreError::NotFound(format!(
                "no row `{row_id}` in table `{}`",
                schema.slug
            )));
        };

        decode_table_row(&row, schema)
    }

    async fn validate_cell_references_locked(
        connection: &Connection,
        schema: &TableSchema,
        cells: &BTreeMap<ColumnName, CellValue>,
    ) -> Result<(), StoreError> {
        for (col_name, cell) in cells {
            let Some(col_def) = schema.column(col_name) else {
                continue;
            };
            match (&col_def.column_type, cell) {
                (ColumnType::EntityRef { target_types }, CellValue::EntityRef(entry_id)) => {
                    Self::check_entry_ref_locked(connection, col_name, entry_id, target_types)
                        .await?;
                }
                (
                    ColumnType::MultiEntityRef { target_types },
                    CellValue::MultiEntityRef(entry_ids),
                ) => {
                    for entry_id in entry_ids {
                        Self::check_entry_ref_locked(connection, col_name, entry_id, target_types)
                            .await?;
                    }
                }
                (ColumnType::RowRef { target_table }, CellValue::RowRef(target_row_id)) => {
                    Self::check_row_ref_locked(connection, col_name, target_table, target_row_id)
                        .await?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    async fn check_entry_ref_locked(
        connection: &Connection,
        col_name: &ColumnName,
        entry_id: &EntryId,
        target_types: &[mnemosyne_core::EntryTypeName],
    ) -> Result<(), StoreError> {
        let mut rows = connection
            .query(
                "SELECT entry_type, status FROM entries WHERE entry_id = ?1",
                [Value::Text(entry_id.as_str().to_owned())],
            )
            .await?;
        let Some(row) = rows.next().await? else {
            return Err(StoreError::InvalidInput(format!(
                "column `{col_name}` references missing entry `{entry_id}`"
            )));
        };
        let entry_type: String = row.get(0)?;
        let status: LifecycleStatus = row.get::<String>(1)?.parse()?;
        if status == LifecycleStatus::Archived {
            return Err(StoreError::InvalidInput(format!(
                "column `{col_name}` references archived entry `{entry_id}`"
            )));
        }
        if !target_types.is_empty()
            && !target_types
                .iter()
                .any(|allowed| allowed.as_str() == entry_type)
        {
            let allowed: Vec<&str> = target_types.iter().map(|t| t.as_str()).collect();
            return Err(StoreError::InvalidInput(format!(
                "column `{col_name}` expects entry type in [{}], got `{entry_type}` (`{entry_id}`)",
                allowed.join(", ")
            )));
        }
        Ok(())
    }

    async fn check_row_ref_locked(
        connection: &Connection,
        col_name: &ColumnName,
        target_table: &TableSlug,
        target_row_id: &RowId,
    ) -> Result<(), StoreError> {
        let target = Self::fetch_table_locked(connection, target_table).await?;
        if target.schema.status == TableStatus::Archived {
            return Err(StoreError::InvalidInput(format!(
                "column `{col_name}` references archived table `{target_table}`"
            )));
        }
        let sql = format!(
            "SELECT \"_status\" FROM {} WHERE \"_row_id\" = ?1",
            target_table.quoted_sql_table_name()
        );
        let mut rows = connection
            .query(&sql, [Value::Text(target_row_id.as_str().to_owned())])
            .await?;
        let Some(row) = rows.next().await? else {
            return Err(StoreError::InvalidInput(format!(
                "column `{col_name}` references missing row `{target_row_id}` in `{target_table}`"
            )));
        };
        let status: RowStatus = row.get::<String>(0)?.parse()?;
        if status == RowStatus::Archived {
            return Err(StoreError::InvalidInput(format!(
                "column `{col_name}` references archived row `{target_row_id}` in `{target_table}`"
            )));
        }
        Ok(())
    }

    async fn sync_row_table_refs_locked(
        connection: &Connection,
        schema: &TableSchema,
        row_id: &RowId,
        row_status: RowStatus,
        cells: &BTreeMap<ColumnName, CellValue>,
    ) -> Result<(), StoreError> {
        connection
            .execute(
                "DELETE FROM table_refs WHERE source_table = ?1 AND source_row_id = ?2",
                [
                    Value::Text(schema.slug.as_str().to_owned()),
                    Value::Text(row_id.as_str().to_owned()),
                ],
            )
            .await?;

        for (col_name, cell) in cells {
            let Some(col_def) = schema.column(col_name) else {
                continue;
            };
            Self::insert_cell_table_refs_locked(
                connection,
                &schema.slug,
                row_id.as_str(),
                row_status.as_str(),
                col_def,
                cell,
            )
            .await?;
        }
        Ok(())
    }

    async fn insert_cell_table_refs_locked(
        connection: &Connection,
        table_slug: &TableSlug,
        row_id_str: &str,
        status_str: &str,
        col_def: &ColumnDef,
        cell: &CellValue,
    ) -> Result<(), StoreError> {
        match (&col_def.column_type, cell) {
            (ColumnType::EntityRef { .. }, CellValue::EntityRef(entry_id)) => {
                insert_table_ref_row(
                    connection,
                    table_slug.as_str(),
                    row_id_str,
                    col_def.name.as_str(),
                    "entity",
                    entry_id.as_str(),
                    None,
                    status_str,
                )
                .await?;
            }
            (ColumnType::MultiEntityRef { .. }, CellValue::MultiEntityRef(entry_ids)) => {
                for entry_id in entry_ids {
                    insert_table_ref_row(
                        connection,
                        table_slug.as_str(),
                        row_id_str,
                        col_def.name.as_str(),
                        "entity",
                        entry_id.as_str(),
                        None,
                        status_str,
                    )
                    .await?;
                }
            }
            (ColumnType::RowRef { target_table }, CellValue::RowRef(target_row_id)) => {
                insert_table_ref_row(
                    connection,
                    table_slug.as_str(),
                    row_id_str,
                    col_def.name.as_str(),
                    "row",
                    target_row_id.as_str(),
                    Some(target_table.as_str()),
                    status_str,
                )
                .await?;
            }
            _ => {}
        }
        Ok(())
    }
}

/// Rewrites every `EntityRef` and `MultiEntityRef` cell across all `tbl_*`
/// tables and updates `table_refs` inside the caller's `merge_entities`
/// transaction.
pub(crate) async fn rewrite_table_entity_refs_locked(
    connection: &Connection,
    source_id: &EntryId,
    target_id: &EntryId,
    now_text: &str,
) -> Result<usize, StoreError> {
    let mut ref_rows = connection
        .query(
            "SELECT source_table, source_row_id, source_column, source_status
             FROM table_refs
             WHERE target_kind = 'entity' AND target_id = ?1
             ORDER BY source_table ASC, source_row_id ASC, source_column ASC",
            [Value::Text(source_id.as_str().to_owned())],
        )
        .await?;
    let mut hits = Vec::new();
    while let Some(row) = ref_rows.next().await? {
        hits.push((
            TableSlug::new(&row.get::<String>(0)?)?,
            RowId::new(&row.get::<String>(1)?)?,
            ColumnName::new(&row.get::<String>(2)?)?,
            row.get::<String>(3)?,
        ));
    }
    drop(ref_rows);

    if hits.is_empty() {
        return Ok(0);
    }

    let mut schemas: BTreeMap<TableSlug, TableSchema> = BTreeMap::new();
    for record in MemoryStore::load_all_table_records_locked(connection).await? {
        schemas.insert(record.schema.slug.clone(), record.schema);
    }

    let mut rewritten_rows: BTreeSet<(TableSlug, RowId)> = BTreeSet::new();

    for (table_slug, row_id, col_name, source_status) in hits {
        let Some(schema) = schemas.get(&table_slug) else {
            continue;
        };
        let Some(col_def) = schema.column(&col_name) else {
            continue;
        };

        match &col_def.column_type {
            ColumnType::EntityRef { .. } => {
                let update_sql = format!(
                    "UPDATE {} SET {} = ?1, \"_updated_at\" = ?2 WHERE \"_row_id\" = ?3",
                    table_slug.quoted_sql_table_name(),
                    col_name.sql_ident()
                );
                connection
                    .execute(
                        &update_sql,
                        [
                            Value::Text(target_id.as_str().to_owned()),
                            Value::Text(now_text.to_owned()),
                            Value::Text(row_id.as_str().to_owned()),
                        ],
                    )
                    .await?;
            }
            ColumnType::MultiEntityRef { .. } => {
                let select_sql = format!(
                    "SELECT {} FROM {} WHERE \"_row_id\" = ?1",
                    col_name.sql_ident(),
                    table_slug.quoted_sql_table_name()
                );
                let mut cell_rows = connection
                    .query(&select_sql, [Value::Text(row_id.as_str().to_owned())])
                    .await?;
                if let Some(cell_row) = cell_rows.next().await?
                    && let Some(raw_json) = cell_row.get::<Option<String>>(0)?
                {
                    let existing_ids: Vec<String> = serde_json::from_str(&raw_json)?;
                    let mut seen = BTreeSet::new();
                    let mut updated_ids = Vec::with_capacity(existing_ids.len());
                    for id_str in existing_ids {
                        let next_id = if id_str == source_id.as_str() {
                            target_id.as_str().to_owned()
                        } else {
                            id_str
                        };
                        if seen.insert(next_id.clone()) {
                            updated_ids.push(next_id);
                        }
                    }
                    drop(cell_rows);
                    let updated_json = serde_json::to_string(&updated_ids)?;
                    let update_sql = format!(
                        "UPDATE {} SET {} = ?1, \"_updated_at\" = ?2 WHERE \"_row_id\" = ?3",
                        table_slug.quoted_sql_table_name(),
                        col_name.sql_ident()
                    );
                    connection
                        .execute(
                            &update_sql,
                            [
                                Value::Text(updated_json),
                                Value::Text(now_text.to_owned()),
                                Value::Text(row_id.as_str().to_owned()),
                            ],
                        )
                        .await?;
                }
            }
            _ => continue,
        }

        connection
            .execute(
                "DELETE FROM table_refs
                 WHERE source_table = ?1 AND source_row_id = ?2
                   AND source_column = ?3 AND target_id = ?4",
                [
                    Value::Text(table_slug.as_str().to_owned()),
                    Value::Text(row_id.as_str().to_owned()),
                    Value::Text(col_name.as_str().to_owned()),
                    Value::Text(source_id.as_str().to_owned()),
                ],
            )
            .await?;
        insert_table_ref_row(
            connection,
            table_slug.as_str(),
            row_id.as_str(),
            col_name.as_str(),
            "entity",
            target_id.as_str(),
            None,
            &source_status,
        )
        .await?;

        rewritten_rows.insert((table_slug, row_id));
    }

    Ok(rewritten_rows.len())
}

#[allow(clippy::too_many_arguments)]
async fn insert_table_ref_row(
    connection: &Connection,
    source_table: &str,
    source_row_id: &str,
    source_column: &str,
    target_kind: &str,
    target_id: &str,
    target_table: Option<&str>,
    source_status: &str,
) -> Result<(), StoreError> {
    connection
        .execute(
            "INSERT OR IGNORE INTO table_refs (
                source_table, source_row_id, source_column,
                target_kind, target_id, target_table, source_status
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            [
                Value::Text(source_table.to_owned()),
                Value::Text(source_row_id.to_owned()),
                Value::Text(source_column.to_owned()),
                Value::Text(target_kind.to_owned()),
                Value::Text(target_id.to_owned()),
                optional_text(target_table),
                Value::Text(source_status.to_owned()),
            ],
        )
        .await?;
    Ok(())
}

fn decode_table_record(row: &Row) -> Result<TableRecord, StoreError> {
    let schema_json: String = row.get(0)?;
    let status: TableStatus = row.get::<String>(1)?.parse()?;
    let created_at = parse_rfc3339_utc(&row.get::<String>(2)?, "created_at")?;
    let updated_at = parse_rfc3339_utc(&row.get::<String>(3)?, "updated_at")?;
    let mut schema: TableSchema = serde_json::from_str(&schema_json)?;
    schema.status = status;
    Ok(TableRecord {
        schema,
        created_at,
        updated_at,
    })
}

pub(crate) fn parse_rfc3339_utc(raw: &str, field: &str) -> Result<DateTime<Utc>, StoreError> {
    DateTime::parse_from_rfc3339(raw)
        .map_err(|error| StoreError::InvalidInput(format!("invalid {field} timestamp: {error}")))
        .map(|dt| dt.with_timezone(&Utc))
}

fn index_create_sql(slug: &TableSlug, col: &ColumnName) -> String {
    format!(
        "CREATE INDEX IF NOT EXISTS \"idx_{}__{}\" ON {} ({})",
        slug.sql_table_name(),
        col.as_str(),
        slug.quoted_sql_table_name(),
        col.sql_ident()
    )
}

fn index_drop_sql(slug: &TableSlug, col: &ColumnName) -> String {
    format!(
        "DROP INDEX IF EXISTS \"idx_{}__{}\"",
        slug.sql_table_name(),
        col.as_str()
    )
}

fn cell_to_turso_value(cell: &CellValue) -> Value {
    match cell {
        CellValue::Text(s) | CellValue::Enum(s) => Value::Text(s.clone()),
        CellValue::Integer(i) => Value::Integer(*i),
        CellValue::Decimal(d) => Value::Real(*d),
        CellValue::Money { amount, .. } => Value::Real(*amount),
        CellValue::Bool(b) => Value::Integer(i64::from(*b)),
        CellValue::Date(d) => Value::Text(d.format("%Y-%m-%d").to_string()),
        CellValue::DateTime(dt) => Value::Text(dt.to_rfc3339_opts(SecondsFormat::Secs, true)),
        CellValue::EntityRef(id) => Value::Text(id.as_str().to_owned()),
        CellValue::RowRef(id) => Value::Text(id.as_str().to_owned()),
        CellValue::Attachment(att) => Value::Text(att.as_str().to_owned()),
        CellValue::MultiEntityRef(ids) => {
            let strings: Vec<&str> = ids.iter().map(|id| id.as_str()).collect();
            Value::Text(serde_json::to_string(&strings).unwrap_or_else(|_| "[]".to_owned()))
        }
    }
}

fn sql_value_to_turso(value: &SqlValue) -> Value {
    match value {
        SqlValue::Null => Value::Null,
        SqlValue::Integer(i) => Value::Integer(*i),
        SqlValue::Real(r) => Value::Real(*r),
        SqlValue::Text(s) => Value::Text(s.clone()),
    }
}

fn decode_cell_from_row(
    row: &Row,
    idx: usize,
    col: &ColumnDef,
) -> Result<Option<CellValue>, StoreError> {
    match &col.column_type {
        ColumnType::Text => Ok(row.get::<Option<String>>(idx)?.map(CellValue::Text)),
        ColumnType::Integer => Ok(row.get::<Option<i64>>(idx)?.map(CellValue::Integer)),
        ColumnType::Decimal { .. } => Ok(row.get::<Option<f64>>(idx)?.map(CellValue::Decimal)),
        ColumnType::Money { default_currency } => {
            let Some(amount) = row.get::<Option<f64>>(idx)? else {
                return Ok(None);
            };
            let currency = match row.get::<Option<String>>(idx + 1)? {
                Some(code) => CurrencyCode::new(&code)?,
                None => default_currency.clone().ok_or_else(|| {
                    StoreError::InvalidInput(format!(
                        "missing currency code for money column `{}`",
                        col.name
                    ))
                })?,
            };
            Ok(Some(CellValue::Money { amount, currency }))
        }
        ColumnType::Bool => Ok(row
            .get::<Option<i64>>(idx)?
            .map(|v| CellValue::Bool(v != 0))),
        ColumnType::Date => match row.get::<Option<String>>(idx)? {
            Some(text) => {
                let date = chrono::NaiveDate::parse_from_str(&text, "%Y-%m-%d").map_err(|e| {
                    StoreError::InvalidInput(format!("stored date `{text}` invalid: {e}"))
                })?;
                Ok(Some(CellValue::Date(date)))
            }
            None => Ok(None),
        },
        ColumnType::DateTime => match row.get::<Option<String>>(idx)? {
            Some(text) => Ok(Some(CellValue::DateTime(parse_rfc3339_utc(
                &text,
                col.name.as_str(),
            )?))),
            None => Ok(None),
        },
        ColumnType::Enum { .. } => Ok(row.get::<Option<String>>(idx)?.map(CellValue::Enum)),
        ColumnType::EntityRef { .. } => match row.get::<Option<String>>(idx)? {
            Some(text) => Ok(Some(CellValue::EntityRef(mnemosyne_core::EntryId::new(
                &text,
            )?))),
            None => Ok(None),
        },
        ColumnType::RowRef { .. } => match row.get::<Option<String>>(idx)? {
            Some(text) => Ok(Some(CellValue::RowRef(RowId::new(&text)?))),
            None => Ok(None),
        },
        ColumnType::MultiEntityRef { .. } => match row.get::<Option<String>>(idx)? {
            Some(json_text) => {
                let raw_ids: Vec<String> = serde_json::from_str(&json_text)?;
                let mut ids = Vec::with_capacity(raw_ids.len());
                for raw in raw_ids {
                    ids.push(mnemosyne_core::EntryId::new(&raw)?);
                }
                Ok(Some(CellValue::MultiEntityRef(ids)))
            }
            None => Ok(None),
        },
        ColumnType::Attachment => match row.get::<Option<String>>(idx)? {
            Some(text) => Ok(Some(CellValue::Attachment(AttachmentRef::new(&text)?))),
            None => Ok(None),
        },
    }
}

fn select_columns_sql(schema: &TableSchema) -> Vec<String> {
    let mut select_cols = vec![
        "\"_row_id\"".to_owned(),
        "\"_status\"".to_owned(),
        "\"_created_at\"".to_owned(),
        "\"_updated_at\"".to_owned(),
        "\"_source\"".to_owned(),
    ];
    for col in &schema.columns {
        select_cols.push(col.name.sql_ident());
        if matches!(col.column_type, ColumnType::Money { .. }) {
            select_cols.push(col.name.currency_sql_ident());
        }
    }
    select_cols
}

fn decode_table_row(row: &Row, schema: &TableSchema) -> Result<TableRow, StoreError> {
    let parsed_id = RowId::new(&row.get::<String>(0)?)?;
    let status: RowStatus = row.get::<String>(1)?.parse()?;
    let created_at = parse_rfc3339_utc(&row.get::<String>(2)?, "created_at")?;
    let updated_at = parse_rfc3339_utc(&row.get::<String>(3)?, "updated_at")?;
    let source: Option<String> = row.get(4)?;

    let mut cells = BTreeMap::new();
    let mut idx = 5usize;
    for col in &schema.columns {
        if let Some(cell) = decode_cell_from_row(row, idx, col)? {
            cells.insert(col.name.clone(), cell);
        }
        idx += if matches!(col.column_type, ColumnType::Money { .. }) {
            2
        } else {
            1
        };
    }

    Ok(TableRow {
        row_id: parsed_id,
        table_slug: schema.slug.clone(),
        status,
        cells,
        source,
        created_at,
        updated_at,
    })
}

fn decode_projected_column(
    row: &Row,
    idx: usize,
    kind: ProjectedValueKind,
) -> Result<JsonValue, StoreError> {
    match kind {
        ProjectedValueKind::Text
        | ProjectedValueKind::Date
        | ProjectedValueKind::DateTime
        | ProjectedValueKind::Enum
        | ProjectedValueKind::EntityRef
        | ProjectedValueKind::RowRef
        | ProjectedValueKind::Attachment => match row.get::<Option<String>>(idx)? {
            Some(s) => Ok(JsonValue::String(s)),
            None => Ok(JsonValue::Null),
        },
        ProjectedValueKind::Integer | ProjectedValueKind::AggregateInteger => {
            match row.get::<Option<i64>>(idx)? {
                Some(i) => Ok(JsonValue::Number(Number::from(i))),
                None => Ok(JsonValue::Null),
            }
        }
        ProjectedValueKind::Decimal | ProjectedValueKind::AggregateFloat => {
            match row.get::<Option<f64>>(idx)? {
                Some(f) => Ok(Number::from_f64(f)
                    .map(JsonValue::Number)
                    .unwrap_or(JsonValue::Null)),
                None => Ok(JsonValue::Null),
            }
        }
        ProjectedValueKind::Bool => match row.get::<Option<i64>>(idx)? {
            Some(i) => Ok(JsonValue::Bool(i != 0)),
            None => Ok(JsonValue::Null),
        },
        ProjectedValueKind::Money => {
            let Some(amount) = row.get::<Option<f64>>(idx)? else {
                return Ok(JsonValue::Null);
            };
            let mut map = Map::new();
            if let Some(num) = Number::from_f64(amount) {
                map.insert("amount".to_owned(), JsonValue::Number(num));
            }
            if let Some(currency) = row.get::<Option<String>>(idx + 1)? {
                map.insert("currency".to_owned(), JsonValue::String(currency));
            }
            Ok(JsonValue::Object(map))
        }
        ProjectedValueKind::MultiEntityRef => match row.get::<Option<String>>(idx)? {
            Some(raw_json) => Ok(serde_json::from_str(&raw_json)?),
            None => Ok(JsonValue::Null),
        },
    }
}
