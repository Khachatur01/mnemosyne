//! Managing entries directly: change any field, rename or move an entry with
//! every link to it, change its status (archiving moves it under `archive/`),
//! or delete it. Inbox proposals go through review instead.

use std::collections::BTreeMap;

use mnemosyne_core::LifecycleStatus;
use mnemosyne_index::normalize_link_target;
use mnemosyne_ingest::inbox::{ARCHIVE_FOLDER, INBOX_FOLDER, keys};
use mnemosyne_okf::{Document, extract_links, rewrite_links};
use mnemosyne_store::{BatchOperation, EntryPath};
use serde_yaml_ng::Value as YamlValue;

use super::{MnemosyneService, OWNER, extra_text_list};
use crate::api_types::{
    DeleteEntryResponse, Patch, UpdateEntryFields, UpdateEntryRequest, UpdateEntryResponse,
};
use crate::error::ServerError;
use crate::restructure::LinkTargets;

/// Frontmatter fields that name other entries by path; they follow a move.
const PATH_FIELDS: [&str; 4] = [
    keys::REFINES,
    keys::CONFLICTS_WITH,
    keys::CONTESTED_BY,
    keys::TARGET_PATH,
];

impl MnemosyneService {
    /// Changes an entry's fields, status or path in one commit. A new path
    /// rewrites every link and path reference to the entry, and its
    /// reminders follow it.
    pub async fn update_entry(
        &self,
        raw_token: Option<&str>,
        path: EntryPath,
        request: UpdateEntryRequest,
    ) -> Result<UpdateEntryResponse, ServerError> {
        self.authenticate(raw_token)?;
        if path.as_str() == "index.md" {
            return Err(ServerError::BadRequest(
                "`index.md` is the vault's own page, not an entry; it is not changed through the API"
                    .to_owned(),
            ));
        }
        let fields = request.into_fields();
        let vault = self.vault();
        let write_lock = self.pipeline.write_lock();
        let _guard = write_lock.lock().await;

        let mut document = vault.read(&path)?;
        let current = status_of(&document)?;
        if current == LifecycleStatus::Inbox || path.as_str().starts_with(INBOX_FOLDER) {
            return Err(ServerError::Conflict(format!(
                "`{path}` is an inbox proposal; review it instead (accept, edit, merge or reject)"
            )));
        }

        let status = match fields.status {
            Some(wanted) => {
                let wanted = LifecycleStatus::from(wanted);
                if wanted == current {
                    current
                } else {
                    current.transition(wanted)?
                }
            }
            None => current,
        };
        let new_path = self.destination(&path, &fields, current, status)?;
        if let Some(entry_type) = &fields.entry_type {
            self.require_entry_type(entry_type.as_str())?;
        }
        apply_fields(&mut document, fields)?;
        document.frontmatter.status = Some(status.as_str().to_owned());
        document.body = self.with_full_links(&document.body)?;
        self.check_type_fields(&document)?;

        let mut writes: BTreeMap<EntryPath, Document> = BTreeMap::new();
        let mut relinked = Vec::new();
        if new_path != path {
            let entries = vault.read_all_entries()?;
            let targets = LinkTargets::of(entries.iter().map(|(entry, _)| entry));
            let old_stem = normalize_link_target(path.as_str());
            let new_stem = normalize_link_target(new_path.as_str());
            document.body = relink(&document.body, &targets, &old_stem, &new_stem);
            for (other, mut other_document) in entries {
                if other == path {
                    continue;
                }
                let body = relink(&other_document.body, &targets, &old_stem, &new_stem);
                let references = repoint_references(&mut other_document, &old_stem, &new_path);
                if body != other_document.body || references {
                    other_document.body = body;
                    relinked.push(other.to_string());
                    writes.insert(other, other_document);
                }
            }
        }
        writes.insert(new_path.clone(), document);

        let mut operations: Vec<BatchOperation> = writes
            .iter()
            .map(|(entry, document)| BatchOperation::Write {
                path: entry.clone(),
                document: document.clone(),
            })
            .collect();
        let message = if new_path == path {
            format!("Edit `{path}` (by {OWNER})")
        } else {
            operations.push(BatchOperation::Remove { path: path.clone() });
            format!(
                "Move `{path}` to `{new_path}`, relinking {} entr{} (by {OWNER})",
                relinked.len(),
                if relinked.len() == 1 { "y" } else { "ies" }
            )
        };
        let reindex: Vec<(EntryPath, Document)> = writes.into_iter().collect();
        let embeddings = self.embed_documents(&reindex).await;
        vault.apply_batch(&operations, &message)?;
        if new_path != path {
            self.index.remove_entry(&path).await?;
        }
        self.reindex(&reindex, &embeddings).await?;

        let mut reminders_moved = 0;
        if new_path != path
            && let Some(store) = &self.notify_store
        {
            reminders_moved = store
                .move_reminders(path.as_str(), new_path.as_str())
                .await?;
        }
        Ok(UpdateEntryResponse {
            previous_path: path.to_string(),
            path: new_path.to_string(),
            status: status.as_str().to_owned(),
            relinked,
            reminders_moved,
        })
    }

    /// Removes an entry in one commit (git history keeps it). Links to it
    /// are left as they are, now leading nowhere; the answer lists where.
    pub async fn delete_entry(
        &self,
        raw_token: Option<&str>,
        path: EntryPath,
    ) -> Result<DeleteEntryResponse, ServerError> {
        self.authenticate(raw_token)?;
        if path.as_str() == "index.md" {
            return Err(ServerError::BadRequest(
                "the vault keeps its `index.md`; edit it instead".to_owned(),
            ));
        }
        let vault = self.vault();
        let write_lock = self.pipeline.write_lock();
        let _guard = write_lock.lock().await;
        vault.read(&path)?;

        let entries = vault.read_all_entries()?;
        let targets = LinkTargets::of(entries.iter().map(|(entry, _)| entry));
        let stem = normalize_link_target(path.as_str());
        let dangling_links_from = entries
            .iter()
            .filter(|(entry, _)| *entry != path)
            .filter(|(_, document)| {
                extract_links(&document.body)
                    .iter()
                    .any(|target| targets.resolve(target).as_deref() == Some(stem.as_str()))
            })
            .map(|(entry, _)| entry.to_string())
            .collect();

        vault.apply_batch(
            &[BatchOperation::Remove { path: path.clone() }],
            &format!("Delete `{path}` (by {OWNER})"),
        )?;
        self.index.remove_entry(&path).await?;
        Ok(DeleteEntryResponse {
            path: path.to_string(),
            dangling_links_from,
        })
    }

    /// Where the entry ends up: the path asked for, or the one its status
    /// implies (archived entries live under `archive/`).
    fn destination(
        &self,
        path: &EntryPath,
        fields: &UpdateEntryFields,
        current: LifecycleStatus,
        status: LifecycleStatus,
    ) -> Result<EntryPath, ServerError> {
        let archived = status == LifecycleStatus::Archived;
        let destination = match &fields.path {
            Some(asked) => asked.clone(),
            None if archived && current != LifecycleStatus::Archived => path.archived()?,
            None if !archived && current == LifecycleStatus::Archived => {
                path.unarchived().unwrap_or_else(|| path.clone())
            }
            None => path.clone(),
        };
        if destination == *path {
            return Ok(destination);
        }
        if path.as_str() == "index.md" || destination.as_str() == "index.md" {
            return Err(ServerError::BadRequest(
                "the vault keeps its `index.md` in place".to_owned(),
            ));
        }
        if destination.as_str().starts_with(INBOX_FOLDER) {
            return Err(ServerError::BadRequest(
                "`inbox/` holds proposals only; choose another path".to_owned(),
            ));
        }
        if destination.as_str().starts_with(ARCHIVE_FOLDER) != archived {
            return Err(ServerError::BadRequest(if archived {
                format!("an archived entry lives under `archive/`, not at `{destination}`")
            } else {
                format!("only archived entries live under `archive/`; `{destination}` would be one")
            }));
        }
        if self.vault().root().join(destination.to_path_buf()).exists() {
            return Err(ServerError::Conflict(format!(
                "`{destination}` is taken; choose another path or merge the entries"
            )));
        }
        Ok(destination)
    }

    /// `due` and `remind` only on types that have them.
    fn check_type_fields(&self, document: &Document) -> Result<(), ServerError> {
        let runtime = self.runtime();
        let entry_type = document.frontmatter.entry_type.as_str();
        let extra = &document.frontmatter.extra;
        if extra.contains_key(keys::DUE) && !runtime.catalog.has_due_dates(entry_type) {
            return Err(ServerError::BadRequest(format!(
                "`due` needs an entry type with due dates; `{entry_type}` has none (clear `due` to change the type)"
            )));
        }
        if extra.contains_key(keys::REMIND) && !runtime.catalog.has_schedules(entry_type) {
            return Err(ServerError::BadRequest(format!(
                "`remind` needs an entry type with schedules; `{entry_type}` has none (clear `remind` to change the type)"
            )));
        }
        if extra.contains_key(keys::REMIND_UNTIL) && !extra.contains_key(keys::REMIND) {
            return Err(ServerError::BadRequest(
                "`remind_until` needs a `remind` schedule".to_owned(),
            ));
        }
        Ok(())
    }
}

fn status_of(document: &Document) -> Result<LifecycleStatus, ServerError> {
    Ok(document
        .frontmatter
        .status
        .as_deref()
        .unwrap_or(LifecycleStatus::Active.as_str())
        .parse()?)
}

/// Writes the changed fields into the document.
fn apply_fields(document: &mut Document, fields: UpdateEntryFields) -> Result<(), ServerError> {
    let frontmatter = &mut document.frontmatter;
    if let Some(title) = fields.title {
        frontmatter.title = title.into_option().map(String::from);
    }
    if let Some(entry_type) = fields.entry_type {
        frontmatter.entry_type = entry_type.to_string();
    }
    if let Some(body) = fields.body {
        let mut body = body.into_string();
        if !body.is_empty() && !body.ends_with('\n') {
            body.push('\n');
        }
        document.body = body;
    }
    if let Some(stale_after) = fields.stale_after {
        frontmatter.stale_after = stale_after.into_option();
    }
    if let Some(author) = fields.author {
        frontmatter.author = author.into_option().map(String::from);
    }
    if let Some(sources) = fields.sources {
        frontmatter.sources = sources.into_iter().map(String::from).collect();
    }
    let extra = &mut frontmatter.extra;
    let mut put = |key: &str, value: Option<YamlValue>| match value {
        Some(value) => {
            extra.insert(key.to_owned(), value);
        }
        None => {
            extra.remove(key);
        }
    };
    if let Some(due) = fields.due {
        put(
            keys::DUE,
            due.into_option()
                .map(|date| YamlValue::String(date.to_string())),
        );
    }
    if let Some(remind) = fields.remind {
        put(
            keys::REMIND,
            remind
                .into_option()
                .map(|cron| YamlValue::String(cron.to_string())),
        );
    }
    if let Some(until) = fields.remind_until {
        put(
            keys::REMIND_UNTIL,
            until
                .into_option()
                .map(|date| YamlValue::String(date.to_string())),
        );
    }
    if let Some(attribution) = fields.attribution {
        let value = match attribution {
            Patch::Set(attribution) => Some(yaml(keys::ATTRIBUTION, &attribution)?),
            Patch::Clear => None,
        };
        put(keys::ATTRIBUTION, value);
    }
    for (key, value) in fields.extra {
        let value = value.map(|value| yaml(&key, &value)).transpose()?;
        put(&key, value);
    }
    Ok(())
}

fn yaml(key: &str, value: &impl serde::Serialize) -> Result<YamlValue, ServerError> {
    serde_yaml_ng::to_value(value)
        .map_err(|error| ServerError::BadRequest(format!("invalid field `{key}`: {error}")))
}

/// `body` with links that lead to `old_stem` written as `new_stem`, keeping
/// any `|alias`.
fn relink(body: &str, targets: &LinkTargets, old_stem: &str, new_stem: &str) -> String {
    rewrite_links(body, |written| {
        (targets.resolve(written).as_deref() == Some(old_stem)).then(|| new_stem.to_owned())
    })
}

/// Points frontmatter path references (`refines`, `conflicts_with`, …) that
/// name the moved entry at its new path. Returns whether any changed.
fn repoint_references(document: &mut Document, old_stem: &str, new_path: &EntryPath) -> bool {
    let extra = &mut document.frontmatter.extra;
    let mut changed = false;
    for key in PATH_FIELDS {
        let names_old = |value: &str| normalize_link_target(value) == old_stem;
        match extra.get(key) {
            Some(YamlValue::Sequence(_)) => {
                let values = extra_text_list(extra, key);
                if values.iter().any(|value| names_old(value)) {
                    let values = values
                        .into_iter()
                        .map(|value| {
                            YamlValue::String(if names_old(&value) {
                                new_path.to_string()
                            } else {
                                value
                            })
                        })
                        .collect();
                    extra.insert(key.to_owned(), YamlValue::Sequence(values));
                    changed = true;
                }
            }
            Some(YamlValue::String(single)) if names_old(single) => {
                extra.insert(key.to_owned(), YamlValue::String(new_path.to_string()));
                changed = true;
            }
            _ => {}
        }
    }
    changed
}
