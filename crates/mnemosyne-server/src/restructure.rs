//! Restructuring knowledge across spaces: writing links in their full form
//! (`[[space/path]]`), moving entries to another space, and renaming a
//! space. Each rewrites the links that lead to what changed, in every space,
//! with one commit per space, so nothing that linked before is left broken.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use mnemosyne_core::{SpaceId, resolve_link_target};
use mnemosyne_index::normalize_link_target;
use mnemosyne_okf::{Document, rewrite_links};
use mnemosyne_store::{BatchOperation, EntryPath, SpaceRepository};

use crate::error::ServerError;
use crate::service::{MnemosyneService, SYSTEM_ACTOR};

/// Every entry of every space, to resolve links against.
struct Knowledge {
    spaces: BTreeMap<SpaceId, SpaceEntries>,
}

struct SpaceEntries {
    repository: Arc<SpaceRepository>,
    entries: Vec<(EntryPath, Document)>,
    /// Entry paths without `.md`.
    stems: BTreeSet<String>,
    /// File name without `.md` to the stems that have it.
    names: BTreeMap<String, Vec<String>>,
}

impl Knowledge {
    fn is_space(&self, candidate: &str) -> bool {
        self.spaces.keys().any(|space| space.as_str() == candidate)
    }

    /// The entry a link written in `own` leads to: its space and path
    /// without `.md`. `None` when it names nothing (a link not yet written).
    fn resolve(&self, written: &str, own: &SpaceId) -> Option<(SpaceId, String)> {
        let target = resolve_link_target(written, own, |candidate| self.is_space(candidate));
        let entries = self.spaces.get(&target.space)?;
        let stem = normalize_link_target(target.path);
        if entries.stems.contains(&stem) {
            return Some((target.space, stem));
        }
        match entries.names.get(&stem).map(Vec::as_slice) {
            Some([only]) if !stem.contains('/') => Some((target.space, only.clone())),
            _ => None,
        }
    }

    /// Rewrites the links of every entry: `relink` gets the entry's space,
    /// the link as written and where it leads, and returns the new target.
    /// Returns the changed documents per space.
    fn relink(
        &self,
        relink: impl Fn(&SpaceId, &str, Option<&(SpaceId, String)>) -> Option<String>,
    ) -> BTreeMap<SpaceId, Vec<(EntryPath, Document)>> {
        let mut changed: BTreeMap<SpaceId, Vec<(EntryPath, Document)>> = BTreeMap::new();
        for (space_id, space) in &self.spaces {
            for (path, document) in &space.entries {
                let body = rewrite_links(&document.body, |written| {
                    let leads_to = self.resolve(written, space_id);
                    relink(space_id, written, leads_to.as_ref())
                });
                if body != document.body {
                    let mut document = document.clone();
                    document.body = body;
                    changed
                        .entry(space_id.clone())
                        .or_default()
                        .push((path.clone(), document));
                }
            }
        }
        changed
    }
}

/// `space/path`, the full form of a link.
fn full_link(space: &SpaceId, stem: &str) -> String {
    format!("{space}/{stem}")
}

impl MnemosyneService {
    /// Reads every space while holding all their write locks.
    async fn with_all_spaces<T>(
        &self,
        work: impl AsyncFnOnce(Knowledge) -> Result<T, ServerError>,
    ) -> Result<T, ServerError> {
        let repositories = self.runtime().spaces.clone();
        let locks: Vec<_> = repositories
            .keys()
            .map(|space_id| self.pipeline.space_lock(space_id))
            .collect();
        let mut guards = Vec::with_capacity(locks.len());
        for lock in &locks {
            guards.push(lock.lock().await);
        }
        let mut spaces = BTreeMap::new();
        for (space_id, repository) in repositories {
            let entries = repository.read_all_entries()?;
            let mut stems = BTreeSet::new();
            let mut names: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for (path, _) in &entries {
                let stem = normalize_link_target(path.as_str());
                let name = stem.rsplit('/').next().unwrap_or(&stem).to_owned();
                names.entry(name).or_default().push(stem.clone());
                stems.insert(stem);
            }
            spaces.insert(
                space_id,
                SpaceEntries {
                    repository,
                    entries,
                    stems,
                    names,
                },
            );
        }
        work(Knowledge { spaces }).await
    }

    /// Commits per space and re-indexes what changed.
    async fn commit_spaces(
        &self,
        knowledge: &Knowledge,
        batches: BTreeMap<SpaceId, Vec<BatchOperation>>,
        message: &str,
    ) -> Result<usize, ServerError> {
        let mut commits = 0;
        let embedder = self.runtime().embedder.clone();
        for (space_id, operations) in batches {
            if operations.is_empty() {
                continue;
            }
            let repository = &knowledge.spaces[&space_id].repository;
            if repository.apply_batch(&operations, message)?.is_some() {
                commits += 1;
            }
            self.index
                .rebuild_space(&space_id, repository, embedder.as_deref())
                .await?;
        }
        Ok(commits)
    }

    /// Writes links that do not name their space (`[[people/sam]]`,
    /// `[[sam]]`) in full (`[[home/people/sam]]`), in every space: links
    /// written before the server wrote them in full itself. Runs at start;
    /// a space with nothing to change gets no commit.
    pub(crate) async fn write_short_links_in_full(&self) -> Result<usize, ServerError> {
        self.with_all_spaces(async |knowledge| {
            let changed = knowledge.relink(|own, written, leads_to| {
                let target =
                    resolve_link_target(written, own, |candidate| knowledge.is_space(candidate));
                (!target.explicit).then(|| match leads_to {
                    Some((space, stem)) => full_link(space, stem),
                    None => full_link(own, &normalize_link_target(target.path)),
                })
            });
            let rewritten: usize = changed.values().map(Vec::len).sum();
            self.commit_spaces(
                &knowledge,
                writes(changed),
                &format!("Write links in full (by {SYSTEM_ACTOR})"),
            )
            .await?;
            Ok(rewritten)
        })
        .await
    }

    /// `body`, written in an entry of `space_id`, with its links in full:
    /// the server stores links only in the `[[space/path]]` form.
    pub(crate) fn with_full_links(
        &self,
        space_id: &SpaceId,
        body: &str,
    ) -> Result<String, ServerError> {
        let repository = self.require_space(space_id)?;
        let space_ids = self.runtime().space_ids.clone();
        let is_space = |candidate: &str| space_ids.iter().any(|known| known.as_str() == candidate);
        let mut stems = BTreeSet::new();
        let mut names: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for path in repository.list()? {
            let stem = normalize_link_target(path.as_str());
            let name = stem.rsplit('/').next().unwrap_or(&stem).to_owned();
            names.entry(name).or_default().push(stem.clone());
            stems.insert(stem);
        }
        Ok(rewrite_links(body, |written| {
            let target = resolve_link_target(written, space_id, is_space);
            if target.explicit {
                return None;
            }
            let stem = normalize_link_target(target.path);
            let leads_to = if stems.contains(&stem) {
                stem
            } else {
                match names.get(&stem).map(Vec::as_slice) {
                    Some([only]) if !stem.contains('/') => only.clone(),
                    _ => stem,
                }
            };
            Some(full_link(space_id, &leads_to))
        }))
    }

    /// Moves entries to another space, keeping their paths, and rewrites
    /// every link to them; links inside them that named their old space
    /// implicitly now name it in full. Reminders follow the entries.
    pub(crate) async fn move_entries(
        &self,
        actor: &str,
        from: &SpaceId,
        to: &SpaceId,
        paths: &[EntryPath],
    ) -> Result<String, ServerError> {
        if from == to {
            return Err(ServerError::BadRequest(
                "entries already are in that space".to_owned(),
            ));
        }
        self.require_space(from)?;
        self.require_space(to)?;
        self.with_all_spaces(async |knowledge| {
            let source = &knowledge.spaces[from];
            let target = &knowledge.spaces[to];
            let mut moving = BTreeMap::new();
            for path in paths {
                if path.as_str() == "index.md" {
                    return Err(ServerError::BadRequest(
                        "a space keeps its own `index.md`".to_owned(),
                    ));
                }
                let Some((_, document)) = source.entries.iter().find(|(entry, _)| entry == path)
                else {
                    return Err(ServerError::NotFound(format!(
                        "no entry `{path}` in space `{from}`"
                    )));
                };
                if target.entries.iter().any(|(entry, _)| entry == path) {
                    return Err(ServerError::Conflict(format!(
                        "space `{to}` already has `{path}`"
                    )));
                }
                moving.insert(
                    normalize_link_target(path.as_str()),
                    (path.clone(), document.clone()),
                );
            }

            // Links to moved entries lead to their new space.
            let mut changed = knowledge.relink(|_, _, leads_to| match leads_to {
                Some((space, stem)) if space == from && moving.contains_key(stem) => {
                    Some(full_link(to, stem))
                }
                _ => None,
            });
            // Entries that move: every implicit link becomes full (to the old
            // space, or to the new one for links between moved entries).
            for (path, document) in moving.values() {
                let body = rewrite_links(&document.body, |written| {
                    let target = resolve_link_target(written, from, |candidate| {
                        knowledge.is_space(candidate)
                    });
                    let leads_to = knowledge.resolve(written, from);
                    match leads_to {
                        Some((space, stem)) if &space == from && moving.contains_key(&stem) => {
                            Some(full_link(to, &stem))
                        }
                        Some((space, stem)) if !target.explicit => Some(full_link(&space, &stem)),
                        None if !target.explicit => {
                            Some(full_link(from, &normalize_link_target(target.path)))
                        }
                        _ => None,
                    }
                });
                let mut document = document.clone();
                document.body = body;
                let source_changes = changed.entry(from.clone()).or_default();
                source_changes.retain(|(changed_path, _)| changed_path != path);
                changed
                    .entry(to.clone())
                    .or_default()
                    .push((path.clone(), document));
            }

            let mut batches = writes(changed);
            batches.entry(from.clone()).or_default().extend(
                moving
                    .values()
                    .map(|(path, _)| BatchOperation::Remove { path: path.clone() }),
            );
            let summary = format!(
                "Move {} entr{} from `{from}` to `{to}`",
                moving.len(),
                if moving.len() == 1 { "y" } else { "ies" }
            );
            // The target first: should anything fail, entries exist twice
            // rather than nowhere.
            let target_batch = batches.remove(to).unwrap_or_default();
            self.commit_spaces(
                &knowledge,
                BTreeMap::from([(to.clone(), target_batch)]),
                &format!("{summary} (by {actor})"),
            )
            .await?;
            self.commit_spaces(&knowledge, batches, &format!("{summary} (by {actor})"))
                .await?;

            let mut reminders = 0;
            if let Some(store) = &self.notify_store {
                for (path, _) in moving.values() {
                    reminders += store
                        .move_reminders((from, path.as_str()), (to, path.as_str()))
                        .await?;
                }
            }
            Ok(format!(
                "{summary}; {reminders} recorded reminders moved with them"
            ))
        })
        .await
    }

    /// Renames a space everywhere: links to it in every space, its folder
    /// (when it is the default `spaces/<id>`), configuration, memberships,
    /// token scopes, reminders and reminder settings, and the index.
    pub(crate) async fn rename_space(
        &self,
        actor: &str,
        old: &SpaceId,
        new: &SpaceId,
    ) -> Result<String, ServerError> {
        if old == new {
            return Err(ServerError::BadRequest(
                "the new name is the old one".to_owned(),
            ));
        }
        self.require_space(old)?;
        if self.runtime().settings.space(new.as_str()).is_some() {
            return Err(ServerError::Conflict(format!(
                "space `{new}` already exists"
            )));
        }
        let summary = format!("Rename space `{old}` to `{new}`");
        self.with_all_spaces(async |knowledge| {
            let changed = knowledge.relink(|own, written, _| {
                let target =
                    resolve_link_target(written, own, |candidate| knowledge.is_space(candidate));
                (target.explicit && &target.space == old)
                    .then(|| full_link(new, &normalize_link_target(target.path)))
            });
            let rewritten: usize = changed.values().map(Vec::len).sum();
            let batches = writes(changed);
            let message = format!("{summary} (by {actor})");
            for (space_id, operations) in &batches {
                knowledge.spaces[space_id]
                    .repository
                    .apply_batch(operations, &message)?;
            }

            // The default folder follows the name; a folder the admin chose stays.
            let configured = self
                .runtime()
                .settings
                .space(old.as_str())
                .cloned()
                .ok_or_else(|| ServerError::NotFound(format!("space `{old}` does not exist")))?;
            let default_folder = std::path::PathBuf::from("spaces").join(old.as_str());
            let new_folder = std::path::PathBuf::from("spaces").join(new.as_str());
            let moves_folder = configured.path == default_folder;
            if moves_folder {
                let target = self.paths.resolve(&new_folder);
                if target.exists() {
                    return Err(ServerError::Conflict(format!(
                        "`{}` already exists",
                        target.display()
                    )));
                }
                std::fs::rename(self.paths.resolve(&default_folder), &target).map_err(|error| {
                    ServerError::Config(format!("cannot move the space folder: {error}"))
                })?;
            }
            let reconfigured = self
                .reconfigure(actor, &summary, BTreeMap::new(), |settings| {
                    let space = settings
                        .spaces
                        .iter_mut()
                        .find(|space| &space.id == old)
                        .expect("space present in the snapshot");
                    space.id = new.clone();
                    if moves_folder {
                        space.path = new_folder.clone();
                    }
                    Ok(())
                })
                .await;
            if let Err(error) = reconfigured {
                if moves_folder {
                    std::fs::rename(
                        self.paths.resolve(&new_folder),
                        self.paths.resolve(&default_folder),
                    )
                    .map_err(|error| {
                        ServerError::Config(format!("cannot move the space folder back: {error}"))
                    })?;
                }
                return Err(error);
            }

            self.policy.rename_space(old, new).await?;
            let reminders = match &self.notify_store {
                Some(store) => store.rename_space(old, new).await?,
                None => 0,
            };
            self.index.purge_space(old).await?;
            // Spaces whose links changed are re-indexed with their new text.
            let embedder = self.runtime().embedder.clone();
            for space_id in batches.keys() {
                let space_id = if space_id == old { new } else { space_id };
                let repository = self.require_space(space_id)?;
                self.index
                    .rebuild_space(space_id, &repository, embedder.as_deref())
                    .await?;
            }
            Ok(format!(
                "{summary}: links rewritten in {}, {reminders} recorded reminders renamed",
                entries_text(rewritten, "")
            ))
        })
        .await
    }
}

/// "1 entry", "3 entries", with an optional word after.
fn entries_text(count: usize, after: &str) -> String {
    let noun = if count == 1 { "entry" } else { "entries" };
    if after.is_empty() {
        format!("{count} {noun}")
    } else {
        format!("{count} {noun} {after}")
    }
}

/// A batch of writes per space.
fn writes(
    changed: BTreeMap<SpaceId, Vec<(EntryPath, Document)>>,
) -> BTreeMap<SpaceId, Vec<BatchOperation>> {
    changed
        .into_iter()
        .map(|(space_id, documents)| {
            let operations = documents
                .into_iter()
                .map(|(path, document)| BatchOperation::Write { path, document })
                .collect();
            (space_id, operations)
        })
        .collect()
}
