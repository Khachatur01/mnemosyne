//! On-demand Obsidian / OKF Markdown + RFC-4180 CSV bundle export and
//! canonical JSON snapshot export from `memory.turso`.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{SecondsFormat, Utc};
use mnemosyne_core::{ChangeSet, LifecycleStatus};
use mnemosyne_notify::TriggerFilter;
use mnemosyne_okf::{Document, Frontmatter, rewrite_links};
use mnemosyne_store::EntryRecord;
use mnemosyne_tables::{CellValue, ColumnType, TableRow, TableSchema};
use serde_json::Value as JsonValue;
use serde_yaml_ng::Value as YamlValue;

use super::MnemosyneService;
use crate::api_types::{
    EntryView, ExportOptions, ExportedFile, JsonExportSnapshot, ObsidianExportBundle, TableRowView,
    TableView,
};
use crate::error::ServerError;

impl MnemosyneService {
    pub async fn export_obsidian(
        &self,
        raw_token: Option<&str>,
        options: ExportOptions,
    ) -> Result<ObsidianExportBundle, ServerError> {
        self.authenticate(raw_token)?;
        let runtime = self.runtime();
        let all_details = self.memory.list_all_entry_details(true).await?;
        let title_by_id: BTreeMap<String, String> = all_details
            .iter()
            .map(|detail| {
                (
                    detail.entry.entry_id.as_str().to_owned(),
                    detail.entry.title.clone(),
                )
            })
            .collect();

        let exported_details: Vec<_> = all_details
            .into_iter()
            .filter(|detail| {
                options.include_archived || detail.entry.status != LifecycleStatus::Archived
            })
            .collect();

        let tables = self.memory.list_tables(options.include_archived).await?;

        let mut files = Vec::new();
        let mut used_paths = BTreeSet::new();

        for detail in &exported_details {
            let entry = &detail.entry;
            let folder = runtime.catalog.folder_for(entry.entry_type.as_str());
            let base_slug = entry_export_slug(entry, folder);
            let relative_path = allocate_unique_entry_path(
                folder,
                &base_slug,
                entry.entry_id.as_str(),
                &mut used_paths,
            )?;

            let mut body = rewrite_links(&entry.body, |target| title_by_id.get(target).cloned());

            if entry.is_entity {
                let dossier = self.memory.entity_dossier(&entry.entry_id).await?;
                if !dossier.table_slices.is_empty() {
                    let tables_md =
                        render_related_tables_markdown(&dossier.table_slices, &title_by_id);
                    if !body.trim().is_empty() {
                        if !body.ends_with('\n') {
                            body.push('\n');
                        }
                        body.push('\n');
                    }
                    body.push_str(&tables_md);
                }
            }

            if !body.is_empty() && !body.ends_with('\n') {
                body.push('\n');
            }

            let frontmatter = build_entry_frontmatter(entry);
            let content = Document::new(frontmatter, body).render()?;
            files.push(ExportedFile {
                relative_path,
                content,
            });
        }

        for table in &tables {
            let rows = self
                .memory
                .list_table_rows(&table.schema.slug, options.include_archived)
                .await?;
            let relative_path = format!("tables/{}.csv", table.schema.slug);
            validate_safe_relative_path(&relative_path)?;
            let content = render_table_csv(&table.schema, &rows, &title_by_id);
            files.push(ExportedFile {
                relative_path,
                content,
            });
        }

        Ok(ObsidianExportBundle {
            generated_at: Utc::now(),
            entry_count: exported_details.len(),
            table_count: tables.len(),
            files,
        })
    }

    pub async fn export_json(
        &self,
        raw_token: Option<&str>,
        options: ExportOptions,
    ) -> Result<JsonExportSnapshot, ServerError> {
        self.authenticate(raw_token)?;
        let entry_details = self
            .memory
            .list_all_entry_details(options.include_archived)
            .await?;
        let entries = entry_details
            .into_iter()
            .map(|detail| {
                EntryView::from_record(detail.entry, detail.outgoing_links, detail.backlinks)
            })
            .collect();

        let table_records = self.memory.list_tables(options.include_archived).await?;
        let mut table_schemas = Vec::with_capacity(table_records.len());
        let mut tables = BTreeMap::new();
        for record in table_records {
            let rows = self
                .memory
                .list_table_rows(&record.schema.slug, options.include_archived)
                .await?;
            let slug = record.schema.slug.as_str().to_owned();
            table_schemas.push(TableView::from(record));
            tables.insert(slug, rows.into_iter().map(TableRowView::from).collect());
        }

        let triggers = self
            .memory
            .list_triggers(&TriggerFilter {
                limit: i64::MAX as usize,
                offset: 0,
                ..TriggerFilter::default()
            })
            .await?;

        let changesets: Vec<ChangeSet> = self
            .memory
            .list_changesets(None, i64::MAX as usize, 0)
            .await?;

        Ok(JsonExportSnapshot {
            version: 2,
            exported_at: Utc::now(),
            entries,
            table_schemas,
            tables,
            triggers,
            changesets,
        })
    }
}

fn build_entry_frontmatter(entry: &EntryRecord) -> Frontmatter {
    let mut extra = BTreeMap::new();
    extra.insert(
        "id".to_owned(),
        YamlValue::String(entry.entry_id.as_str().to_owned()),
    );
    extra.insert(
        "attribution".to_owned(),
        YamlValue::String(entry.attribution.as_str().to_owned()),
    );
    extra.insert(
        "aliases".to_owned(),
        YamlValue::Sequence(
            entry
                .aliases
                .iter()
                .map(|alias| YamlValue::String(alias.clone()))
                .collect(),
        ),
    );
    let fields_obj = JsonValue::Object(
        entry
            .fields
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    );
    extra.insert("fields".to_owned(), json_to_yaml(&fields_obj));
    if entry.sensitive {
        extra.insert("sensitive".to_owned(), YamlValue::Bool(true));
    }
    if let Some(slug) = &entry.slug {
        extra.insert(
            "slug".to_owned(),
            YamlValue::String(slug.as_str().to_owned()),
        );
    }
    if let Some(merged_into) = &entry.merged_into {
        extra.insert(
            "merged_into".to_owned(),
            YamlValue::String(merged_into.as_str().to_owned()),
        );
    }

    Frontmatter {
        entry_type: entry.entry_type.to_string(),
        title: Some(entry.title.clone()),
        status: Some(entry.status.as_str().to_owned()),
        stale_after: entry.stale_after,
        sources: entry.sources.clone(),
        author: entry.author.clone(),
        extra,
    }
}

fn json_to_yaml(value: &JsonValue) -> YamlValue {
    match value {
        JsonValue::Null => YamlValue::Null,
        JsonValue::Bool(flag) => YamlValue::Bool(*flag),
        JsonValue::Number(num) => {
            if let Some(integer) = num.as_i64() {
                YamlValue::Number(serde_yaml_ng::Number::from(integer))
            } else if let Some(unsigned) = num.as_u64() {
                YamlValue::Number(serde_yaml_ng::Number::from(unsigned))
            } else if let Some(float) = num.as_f64() {
                YamlValue::Number(serde_yaml_ng::Number::from(float))
            } else {
                YamlValue::Null
            }
        }
        JsonValue::String(text) => YamlValue::String(text.clone()),
        JsonValue::Array(items) => YamlValue::Sequence(items.iter().map(json_to_yaml).collect()),
        JsonValue::Object(map) => {
            let mut mapping = serde_yaml_ng::Mapping::new();
            for (key, val) in map {
                mapping.insert(YamlValue::String(key.clone()), json_to_yaml(val));
            }
            YamlValue::Mapping(mapping)
        }
    }
}

fn entry_export_slug(entry: &EntryRecord, folder: &str) -> String {
    if let Some(slug) = &entry.slug {
        let raw = slug.as_str();
        let stripped = raw
            .strip_prefix(&format!("{folder}/"))
            .unwrap_or(raw)
            .replace('/', "-");
        let sanitized = sanitize_filename_segment(&stripped);
        if !sanitized.is_empty() {
            return sanitized;
        }
    }
    let from_title = sanitize_filename_segment(&entry.title);
    if !from_title.is_empty() {
        return from_title;
    }
    entry.entry_id.as_str().to_owned()
}

fn sanitize_filename_segment(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if (ch == '-' || ch == '_' || ch.is_whitespace()) && !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out.chars().take(80).collect()
}

fn allocate_unique_entry_path(
    folder: &str,
    base_slug: &str,
    entry_id: &str,
    used_paths: &mut BTreeSet<String>,
) -> Result<String, ServerError> {
    let safe_folder = sanitize_filename_segment(folder);
    let folder_part = if safe_folder.is_empty() {
        "notes"
    } else {
        safe_folder.as_str()
    };
    let candidate = format!("entries/{folder_part}/{base_slug}.md");
    let chosen = if used_paths.insert(candidate.clone()) {
        candidate
    } else {
        let short_id = entry_id
            .strip_prefix("ent_")
            .unwrap_or(entry_id)
            .chars()
            .take(8)
            .collect::<String>();
        let disambiguated = format!("entries/{folder_part}/{base_slug}-{short_id}.md");
        if used_paths.insert(disambiguated.clone()) {
            disambiguated
        } else {
            let full = format!("entries/{folder_part}/{entry_id}.md");
            used_paths.insert(full.clone());
            full
        }
    };
    validate_safe_relative_path(&chosen)?;
    Ok(chosen)
}

fn validate_safe_relative_path(path: &str) -> Result<(), ServerError> {
    if path.is_empty() || path.starts_with('/') || path.contains('\\') || path.contains('\0') {
        return Err(ServerError::BadRequest(format!(
            "unsafe export relative path `{path}`"
        )));
    }
    if path
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(ServerError::BadRequest(format!(
            "unsafe export relative path `{path}`"
        )));
    }
    Ok(())
}

fn render_related_tables_markdown(
    slices: &[mnemosyne_store::DossierTableSlice],
    title_by_id: &BTreeMap<String, String>,
) -> String {
    let mut out = String::from("## Related Records\n");
    for slice in slices {
        out.push('\n');
        out.push_str(&format!(
            "### {} (`{}`)\n\n",
            slice.schema.title, slice.schema.slug
        ));
        let mut headers: Vec<String> = slice
            .schema
            .columns
            .iter()
            .map(|col| col.name.as_str().to_owned())
            .collect();
        headers.push("_row_id".to_owned());

        out.push_str("| ");
        out.push_str(&headers.join(" | "));
        out.push_str(" |\n| ");
        out.push_str(
            &headers
                .iter()
                .map(|_| "---")
                .collect::<Vec<_>>()
                .join(" | "),
        );
        out.push_str(" |\n");

        for row in &slice.rows {
            let mut cells = Vec::with_capacity(headers.len());
            for col in &slice.schema.columns {
                let formatted = row
                    .cells
                    .get(&col.name)
                    .map(|val| format_cell_markdown(val, title_by_id))
                    .unwrap_or_default();
                cells.push(escape_markdown_cell(&formatted));
            }
            cells.push(escape_markdown_cell(row.row_id.as_str()));
            out.push_str("| ");
            out.push_str(&cells.join(" | "));
            out.push_str(" |\n");
        }
    }
    out
}

fn format_cell_markdown(value: &CellValue, title_by_id: &BTreeMap<String, String>) -> String {
    match value {
        CellValue::EntityRef(entry_id) => match title_by_id.get(entry_id.as_str()) {
            Some(title) => format!("[[{title}]] ({entry_id})"),
            None => entry_id.as_str().to_owned(),
        },
        CellValue::MultiEntityRef(ids) => ids
            .iter()
            .map(|entry_id| match title_by_id.get(entry_id.as_str()) {
                Some(title) => format!("[[{title}]] ({entry_id})"),
                None => entry_id.as_str().to_owned(),
            })
            .collect::<Vec<_>>()
            .join(", "),
        other => format_cell_plain(other, title_by_id),
    }
}

fn escape_markdown_cell(text: &str) -> String {
    text.replace('\r', "")
        .replace('\n', " ")
        .replace('|', "\\|")
}

fn format_cell_plain(value: &CellValue, title_by_id: &BTreeMap<String, String>) -> String {
    match value {
        CellValue::Text(s) | CellValue::Enum(s) => s.clone(),
        CellValue::Integer(i) => i.to_string(),
        CellValue::Decimal(d) => d.to_string(),
        CellValue::Money { amount, currency } => format!("{amount} {currency}"),
        CellValue::Bool(b) => b.to_string(),
        CellValue::Date(d) => d.format("%Y-%m-%d").to_string(),
        CellValue::DateTime(dt) => dt.to_rfc3339_opts(SecondsFormat::Secs, true),
        CellValue::EntityRef(id) => match title_by_id.get(id.as_str()) {
            Some(title) => format!("{title} ({id})"),
            None => id.as_str().to_owned(),
        },
        CellValue::RowRef(id) => id.as_str().to_owned(),
        CellValue::MultiEntityRef(ids) => ids
            .iter()
            .map(|id| match title_by_id.get(id.as_str()) {
                Some(title) => format!("{title} ({id})"),
                None => id.as_str().to_owned(),
            })
            .collect::<Vec<_>>()
            .join("; "),
        CellValue::Attachment(att) => att.as_str().to_owned(),
    }
}

fn render_table_csv(
    schema: &TableSchema,
    rows: &[TableRow],
    title_by_id: &BTreeMap<String, String>,
) -> String {
    let mut header = vec![
        "_row_id".to_owned(),
        "_status".to_owned(),
        "_created_at".to_owned(),
        "_updated_at".to_owned(),
        "_source".to_owned(),
    ];
    for col in &schema.columns {
        header.push(col.name.as_str().to_owned());
        if matches!(col.column_type, ColumnType::Money { .. }) {
            header.push(format!("{}_currency", col.name));
        }
    }

    let mut out = String::new();
    push_csv_row(&mut out, &header);

    for row in rows {
        let mut fields = vec![
            row.row_id.as_str().to_owned(),
            row.status.as_str().to_owned(),
            row.created_at.to_rfc3339_opts(SecondsFormat::Secs, true),
            row.updated_at.to_rfc3339_opts(SecondsFormat::Secs, true),
            row.source.clone().unwrap_or_default(),
        ];
        for col in &schema.columns {
            match (&col.column_type, row.cells.get(&col.name)) {
                (ColumnType::Money { .. }, Some(CellValue::Money { amount, currency })) => {
                    fields.push(amount.to_string());
                    fields.push(currency.as_str().to_owned());
                }
                (ColumnType::Money { .. }, None) => {
                    fields.push(String::new());
                    fields.push(String::new());
                }
                (_, Some(val)) => fields.push(format_cell_plain(val, title_by_id)),
                (_, None) => fields.push(String::new()),
            }
        }
        push_csv_row(&mut out, &fields);
    }

    out
}

fn push_csv_row(out: &mut String, fields: &[String]) {
    for (index, field) in fields.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let needs_quoting = field.contains([',', '"', '\r', '\n']);
        if needs_quoting {
            out.push('"');
            for ch in field.chars() {
                if ch == '"' {
                    out.push('"');
                }
                out.push(ch);
            }
            out.push('"');
        } else {
            out.push_str(field);
        }
    }
    out.push_str("\r\n");
}
