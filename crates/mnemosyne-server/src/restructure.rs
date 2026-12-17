//! Links between entries of the vault. The server stores a link as the
//! path of the entry it leads to, without `.md` (`[[people/sam]]`): a link
//! that names an entry only by its file name (`[[sam]]`) is written out when
//! the name is unique. Also the one-time upgrades: from one repository per
//! space to the single vault, and entries into `entries/`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use mnemosyne_index::normalize_link_target;
use mnemosyne_ingest::inbox::{ARCHIVE_FOLDER, ENTRIES_FOLDER, INBOX_FOLDER};
use mnemosyne_okf::rewrite_links;
use mnemosyne_store::{BatchOperation, EntryPath, Vault};
use serde_yaml_ng::Value as YamlValue;

use crate::error::ServerError;
use crate::service::MnemosyneService;
use crate::settings::StatePaths;

/// The entries of the vault, to resolve links against.
pub(crate) struct LinkTargets {
    /// Entry paths without `.md`.
    stems: BTreeSet<String>,
    /// File name without `.md` to the stems that have it.
    names: BTreeMap<String, Vec<String>>,
}

impl LinkTargets {
    pub(crate) fn of<'a>(paths: impl IntoIterator<Item = &'a EntryPath>) -> Self {
        let mut stems = BTreeSet::new();
        let mut names: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for path in paths {
            let stem = normalize_link_target(path.as_str());
            let name = stem.rsplit('/').next().unwrap_or(&stem).to_owned();
            names.entry(name).or_default().push(stem.clone());
            stems.insert(stem);
        }
        Self { stems, names }
    }

    /// The entry a link leads to, as a path without `.md`: the path as
    /// written when an entry has it, else the one entry with that file name.
    /// `None` when it names nothing yet, or more than one entry.
    pub(crate) fn resolve(&self, written: &str) -> Option<String> {
        let stem = normalize_link_target(written);
        if self.stems.contains(&stem) {
            return Some(stem);
        }
        match self.names.get(&stem).map(Vec::as_slice) {
            Some([only]) if !stem.contains('/') => Some(only.clone()),
            _ => None,
        }
    }

    /// `body` with each link that names a unique entry by file name written
    /// as that entry's path.
    pub(crate) fn write_out(&self, body: &str) -> String {
        rewrite_links(body, |written| {
            let stem = normalize_link_target(written);
            self.resolve(written).filter(|resolved| *resolved != stem)
        })
    }
}

impl MnemosyneService {
    /// `body` with its links written as entry paths (see [`LinkTargets`]).
    pub(crate) fn with_full_links(&self, body: &str) -> Result<String, ServerError> {
        let paths = self.vault().list()?;
        Ok(LinkTargets::of(&paths).write_out(body))
    }
}

/// Upgrades a state directory from one repository per space: the one space
/// under `spaces/` becomes the vault, and links that named it
/// (`[[private/people/sam]]`) lose that part (`[[people/sam]]`), in one
/// commit. Several spaces are refused: they must be merged by hand first.
/// Returns what happened, for the log.
pub(crate) fn adopt_space_as_vault(paths: &StatePaths) -> Result<Option<String>, ServerError> {
    if paths.vault.join(".git").is_dir() {
        return Ok(None);
    }
    let spaces_dir = paths.retired_spaces_dir();
    let Ok(entries) = std::fs::read_dir(&spaces_dir) else {
        return Ok(None);
    };
    let mut spaces: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.join(".git").is_dir())
        .collect();
    spaces.sort();
    let space = match spaces.as_slice() {
        [] => return Ok(None),
        [only] => only.clone(),
        several => {
            return Err(ServerError::Config(format!(
                "found {} space repositories under `{}`; this server keeps one vault, so \
                 merge them into one and leave only it there",
                several.len(),
                spaces_dir.display()
            )));
        }
    };
    let space_id = space
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_owned();
    let rewritten = drop_space_from_links(&space, &space_id)?;
    if let Some(parent) = paths.vault.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            ServerError::Config(format!("cannot create `{}`: {error}", parent.display()))
        })?;
    }
    std::fs::rename(&space, &paths.vault).map_err(|error| {
        ServerError::Config(format!(
            "cannot move `{}` to `{}`: {error}",
            space.display(),
            paths.vault.display()
        ))
    })?;
    let _ = std::fs::remove_dir(&spaces_dir);
    Ok(Some(format!(
        "moved space `{space_id}` to the vault at `{}`; links rewritten in {rewritten} entries",
        paths.vault.display()
    )))
}

/// Rewrites `[[space_id/path]]` to `[[path]]` in every entry of the
/// repository at `root`, in one commit. Safe to run again.
fn drop_space_from_links(root: &Path, space_id: &str) -> Result<usize, ServerError> {
    let repository = Vault::init_or_open(root, Default::default())?;
    let prefix = format!("{space_id}/");
    let mut operations = Vec::new();
    for (path, mut document) in repository.read_all_entries()? {
        let body = rewrite_links(&document.body, |written| {
            written.trim().strip_prefix(&prefix).map(ToOwned::to_owned)
        });
        if body != document.body {
            document.body = body;
            operations.push(BatchOperation::Write { path, document });
        }
    }
    let rewritten = operations.len();
    if rewritten > 0 {
        repository.apply_batch(
            &operations,
            &format!("Links no longer name the `{space_id}` space: it is the whole vault now"),
        )?;
    }
    Ok(rewritten)
}

/// Removes the archived copies an earlier build kept of merged inbox
/// proposals (archived entries with `merged_into`), in one commit: a merge
/// now removes the proposal, and the copies only cluttered tools that show
/// every file, such as Obsidian. Git history keeps them. Safe to run again.
pub(crate) fn remove_merged_copies(paths: &StatePaths) -> Result<usize, ServerError> {
    if !paths.vault.join(".git").is_dir() {
        return Ok(0);
    }
    let vault = Vault::init_or_open(&paths.vault, Default::default())?;
    let operations: Vec<_> = vault
        .read_all_entries()?
        .into_iter()
        .filter(|(_, document)| {
            document.frontmatter.status.as_deref() == Some("archived")
                && document.frontmatter.extra.contains_key("merged_into")
        })
        .map(|(path, _)| BatchOperation::Remove { path })
        .collect();
    if !operations.is_empty() {
        vault.apply_batch(
            &operations,
            "Remove archived copies of merged proposals: their content lives in the entries they were merged into",
        )?;
    }
    Ok(operations.len())
}

/// Where an entry of an earlier layout goes now that entries live under
/// `entries/`: `projects/x.md` to `entries/projects/x.md`, an archived
/// `archive/projects/x.md` to `archive/entries/projects/x.md`. The root
/// index, the inbox, rejected proposals (`archive/inbox/`) and what is
/// already in place stay.
fn entries_location(path: &str) -> Option<String> {
    if path == "index.md" || path.starts_with(INBOX_FOLDER) || path.starts_with(ENTRIES_FOLDER) {
        return None;
    }
    match path.strip_prefix(ARCHIVE_FOLDER) {
        Some(rest) if rest.starts_with(INBOX_FOLDER) || rest.starts_with(ENTRIES_FOLDER) => None,
        Some(rest) => Some(format!("{ARCHIVE_FOLDER}{ENTRIES_FOLDER}{rest}")),
        None => Some(format!("{ENTRIES_FOLDER}{path}")),
    }
}

/// Moves the entries of an earlier layout, where type folders sat beside
/// `inbox/` and `archive/`, under `entries/` (see [`entries_location`]),
/// rewriting links and path fields (`refines`, `x-target-path`, …) to the
/// new paths, in one commit. Files that are not entries stay where they
/// are. Returns the moves, for reminders to follow. Safe to run again.
pub(crate) fn move_entries_into_folder(
    paths: &StatePaths,
) -> Result<Vec<(EntryPath, EntryPath)>, ServerError> {
    if !paths.vault.join(".git").is_dir() {
        return Ok(Vec::new());
    }
    let vault = Vault::init_or_open(&paths.vault, Default::default())?;
    let entries = vault.read_all_entries()?;
    let mut moves = BTreeMap::new();
    for (path, _) in &entries {
        if let Some(new_path) = entries_location(path.as_str()) {
            moves.insert(path.clone(), EntryPath::new(&new_path)?);
        }
    }
    if moves.is_empty() {
        return Ok(Vec::new());
    }
    let targets = LinkTargets::of(entries.iter().map(|(path, _)| path));
    let stems: BTreeMap<String, String> = moves
        .iter()
        .map(|(old, new)| {
            (
                normalize_link_target(old.as_str()),
                normalize_link_target(new.as_str()),
            )
        })
        .collect();
    let new_reference = |value: &str| -> Option<String> {
        let stem = normalize_link_target(value);
        match stems.get(&stem) {
            Some(new_stem) => Some(format!("{new_stem}.md")),
            // A proposal's target need not exist yet.
            None => entries_location(&format!("{stem}.md")),
        }
    };
    let mut operations = Vec::new();
    for (path, mut document) in entries {
        let body = rewrite_links(&document.body, |written| {
            let stem = targets.resolve(written)?;
            stems.get(&stem).cloned()
        });
        let mut changed = body != document.body;
        document.body = body;
        let extra = &mut document.frontmatter.extra;
        for key in &crate::service::PATH_FIELDS {
            let rewritten = match extra.get(*key) {
                Some(YamlValue::String(single)) => new_reference(single).map(YamlValue::String),
                Some(YamlValue::Sequence(items)) => {
                    let values: Vec<YamlValue> = items
                        .iter()
                        .map(|item| match item.as_str().and_then(new_reference) {
                            Some(new_value) => YamlValue::String(new_value),
                            None => item.clone(),
                        })
                        .collect();
                    (values != *items).then_some(YamlValue::Sequence(values))
                }
                _ => None,
            };
            if let Some(value) = rewritten {
                extra.insert((*key).to_owned(), value);
                changed = true;
            }
        }
        match moves.get(&path) {
            Some(new_path) => {
                operations.push(BatchOperation::Remove { path: path.clone() });
                operations.push(BatchOperation::Write {
                    path: new_path.clone(),
                    document,
                });
            }
            None if changed => operations.push(BatchOperation::Write { path, document }),
            None => {}
        }
    }
    vault.apply_batch(
        &operations,
        &format!(
            "Move {} entries under `entries/`, apart from the inbox and the archive",
            moves.len()
        ),
    )?;
    Ok(moves.into_iter().collect())
}
