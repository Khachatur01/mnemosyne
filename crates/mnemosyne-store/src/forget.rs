use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;

use git2::{ObjectType, Oid, ReferenceType, Repository, Sort, Tree};

use crate::entry_path::EntryPath;
use crate::error::StoreError;
use crate::repository::ROOT_INDEX;

/// Summary of what a `hard_forget` history rewrite changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForgetReport {
    /// Commits whose tree or parentage changed and were re-created.
    pub commits_rewritten: usize,
    /// Commits that only touched the forgotten entry and were dropped entirely.
    pub commits_elided: usize,
    /// Commits whose trees contained the forgotten entry (or its archived copy).
    pub trees_cleaned: usize,
}

pub(crate) fn hard_forget_in_repository(
    space_root: &Path,
    repository: &Repository,
    target: &EntryPath,
) -> Result<ForgetReport, StoreError> {
    if target.as_str() == ROOT_INDEX {
        return Err(StoreError::InvalidPath(
            target.to_string(),
            "the root index cannot be forgotten",
        ));
    }

    let targets = related_paths(target)?;
    let target_segments: Vec<Vec<&str>> = targets
        .iter()
        .map(|entry_path| entry_path.segments().collect())
        .collect();

    let direct_refs = collect_direct_references(repository)?;
    let head_detached_target = if repository.head_detached()? {
        repository
            .head()
            .ok()
            .and_then(|head| head.peel_to_commit().ok())
            .map(|commit| commit.id())
    } else {
        None
    };

    let mut walk = repository.revwalk()?;
    walk.set_sorting(Sort::TOPOLOGICAL | Sort::REVERSE)?;
    for (_, commit_oid) in &direct_refs {
        walk.push(*commit_oid)?;
    }
    if let Ok(head) = repository.head()
        && let Ok(commit) = head.peel_to_commit()
    {
        walk.push(commit.id())?;
    }

    let mut commit_mapping: HashMap<Oid, Oid> = HashMap::new();
    let mut commits_rewritten = 0usize;
    let mut commits_elided = 0usize;
    let mut trees_cleaned = 0usize;

    for oid_result in walk {
        let old_oid = oid_result?;
        let old_commit = repository.find_commit(old_oid)?;
        let original_tree = old_commit.tree()?;

        let mut cleaned_tree_oid = original_tree.id();
        for segments in &target_segments {
            let current_tree = repository.find_tree(cleaned_tree_oid)?;
            cleaned_tree_oid = remove_segments_from_tree(repository, &current_tree, segments)?;
        }

        let tree_was_modified = cleaned_tree_oid != original_tree.id();
        if tree_was_modified {
            trees_cleaned += 1;
        }

        let original_parents: Vec<Oid> = old_commit.parent_ids().collect();
        let mut mapped_parents: Vec<Oid> = Vec::with_capacity(original_parents.len());
        for parent_oid in &original_parents {
            let mapped = commit_mapping
                .get(parent_oid)
                .copied()
                .unwrap_or(*parent_oid);
            if mapped_parents.last().copied() != Some(mapped) {
                mapped_parents.push(mapped);
            }
        }

        // If stripping the entry left the tree identical to its sole parent, drop the commit.
        if tree_was_modified && mapped_parents.len() == 1 {
            let sole_parent = repository.find_commit(mapped_parents[0])?;
            if sole_parent.tree_id() == cleaned_tree_oid {
                commit_mapping.insert(old_oid, sole_parent.id());
                commits_elided += 1;
                continue;
            }
        }

        if !tree_was_modified && mapped_parents == original_parents {
            commit_mapping.insert(old_oid, old_oid);
            continue;
        }

        let cleaned_tree = repository.find_tree(cleaned_tree_oid)?;
        let parent_commits: Vec<git2::Commit<'_>> = mapped_parents
            .iter()
            .map(|parent_oid| repository.find_commit(*parent_oid))
            .collect::<Result<Vec<_>, _>>()?;
        let parent_refs: Vec<&git2::Commit<'_>> = parent_commits.iter().collect();

        let raw_message = old_commit.message().unwrap_or_default();
        let message = if tree_was_modified {
            redact_paths_in_message(raw_message, &targets)
        } else {
            raw_message.to_owned()
        };

        let new_oid = repository.commit(
            None,
            &old_commit.author(),
            &old_commit.committer(),
            &message,
            &cleaned_tree,
            &parent_refs,
        )?;
        commit_mapping.insert(old_oid, new_oid);
        commits_rewritten += 1;
    }

    // Update branch/tag references and detached HEAD if needed.
    let _ = repository.reflog_delete("HEAD");
    for (reference_name, old_target) in &direct_refs {
        let _ = repository.reflog_delete(reference_name);
        if let Some(&new_target) = commit_mapping.get(old_target)
            && new_target != *old_target
        {
            repository.reference(reference_name, new_target, true, "hard-forget")?;
        }
    }
    if let Some(old_head) = head_detached_target
        && let Some(&new_head) = commit_mapping.get(&old_head)
        && new_head != old_head
    {
        repository.set_head_detached(new_head)?;
    }

    // Remove working-tree files and reset the staging index to match the new HEAD tree.
    for entry_path in &targets {
        remove_working_file_and_empty_parents(
            space_root,
            &space_root.join(entry_path.to_path_buf()),
        )?;
    }
    if let Ok(head) = repository.head() {
        let head_tree = head.peel_to_tree()?;
        let mut index = repository.index()?;
        index.read_tree(&head_tree)?;
        index.write()?;
    }

    purge_reflogs_and_unreachable_objects(repository)?;

    Ok(ForgetReport {
        commits_rewritten,
        commits_elided,
        trees_cleaned,
    })
}

fn related_paths(target: &EntryPath) -> Result<Vec<EntryPath>, StoreError> {
    let mut set = BTreeSet::new();
    set.insert(target.clone());
    set.insert(target.archived()?);
    if let Some(active) = target.unarchived() {
        set.insert(active);
    }
    Ok(set.into_iter().collect())
}

fn collect_direct_references(repository: &Repository) -> Result<Vec<(String, Oid)>, StoreError> {
    let mut direct_refs = Vec::new();
    for reference_result in repository.references()? {
        let reference = reference_result?;
        if reference.kind() == Some(ReferenceType::Direct)
            && let (Some(name), Some(target_oid)) = (reference.name(), reference.target())
            && repository.find_commit(target_oid).is_ok()
        {
            direct_refs.push((name.to_owned(), target_oid));
        }
    }
    Ok(direct_refs)
}

fn remove_segments_from_tree(
    repository: &Repository,
    tree: &Tree<'_>,
    segments: &[&str],
) -> Result<Oid, StoreError> {
    let Some((&first, rest)) = segments.split_first() else {
        return Ok(tree.id());
    };
    let Some(entry) = tree.get_name(first) else {
        return Ok(tree.id());
    };

    if rest.is_empty() {
        let mut builder = repository.treebuilder(Some(tree))?;
        builder.remove(first)?;
        return Ok(builder.write()?);
    }

    if entry.kind() != Some(ObjectType::Tree) {
        return Ok(tree.id());
    }
    let subtree = repository.find_tree(entry.id())?;
    let updated_subtree_oid = remove_segments_from_tree(repository, &subtree, rest)?;
    if updated_subtree_oid == subtree.id() {
        return Ok(tree.id());
    }

    let updated_subtree = repository.find_tree(updated_subtree_oid)?;
    let mut builder = repository.treebuilder(Some(tree))?;
    if updated_subtree.is_empty() {
        builder.remove(first)?;
    } else {
        builder.insert(first, updated_subtree_oid, entry.filemode())?;
    }
    Ok(builder.write()?)
}

fn redact_paths_in_message(message: &str, targets: &[EntryPath]) -> String {
    let mut sanitized = message.to_owned();
    // Replace longer paths (like `archive/foo.md`) before shorter suffixes (`foo.md`).
    let mut ordered: Vec<&str> = targets.iter().map(EntryPath::as_str).collect();
    ordered.sort_by_key(|item| std::cmp::Reverse(item.len()));
    for path_text in ordered {
        sanitized = sanitized.replace(path_text, "[forgotten]");
    }
    sanitized
}

fn remove_working_file_and_empty_parents(
    space_root: &Path,
    file_path: &Path,
) -> Result<(), StoreError> {
    if file_path.exists() {
        fs::remove_file(file_path)?;
    }
    let mut current = file_path.parent();
    while let Some(directory) = current {
        if directory == space_root || !directory.starts_with(space_root) {
            break;
        }
        if directory.exists() && fs::read_dir(directory)?.next().is_none() {
            fs::remove_dir(directory)?;
            current = directory.parent();
        } else {
            break;
        }
    }
    Ok(())
}

fn purge_reflogs_and_unreachable_objects(repository: &Repository) -> Result<(), StoreError> {
    let git_dir = repository.path().to_owned();
    let logs_dir = git_dir.join("logs");
    if logs_dir.exists() {
        fs::remove_dir_all(&logs_dir)?;
    }
    let orig_head = git_dir.join("ORIG_HEAD");
    if orig_head.exists() {
        fs::remove_file(&orig_head)?;
    }

    let objects_dir = git_dir.join("objects");
    let pack_dir = objects_dir.join("pack");
    let staging_dir = objects_dir.join("pack_forget_staging");
    if staging_dir.exists() {
        fs::remove_dir_all(&staging_dir)?;
    }
    fs::create_dir_all(&staging_dir)?;
    fs::create_dir_all(&pack_dir)?;

    let mut walk = repository.revwalk()?;
    for reference_result in repository.references()? {
        let reference = reference_result?;
        if let Ok(commit) = reference.peel_to_commit() {
            walk.push(commit.id())?;
        }
    }
    if let Ok(head) = repository.head()
        && let Ok(commit) = head.peel_to_commit()
    {
        walk.push(commit.id())?;
    }

    let mut packbuilder = repository.packbuilder()?;
    packbuilder.insert_walk(&mut walk)?;
    for reference_result in repository.references()? {
        let reference = reference_result?;
        if let Some(target_oid) = reference.target() {
            let _ = packbuilder.insert_object(target_oid, None);
        }
    }

    if packbuilder.object_count() > 0 {
        packbuilder.write(&staging_dir, 0)?;
    }

    let mut fresh_pack_files = HashSet::new();
    for entry in fs::read_dir(&staging_dir)? {
        let entry = entry?;
        let file_name = entry.file_name();
        fresh_pack_files.insert(file_name.clone());
        fs::rename(entry.path(), pack_dir.join(file_name))?;
    }
    fs::remove_dir_all(&staging_dir)?;

    for entry in fs::read_dir(&pack_dir)? {
        let entry = entry?;
        if !fresh_pack_files.contains(&entry.file_name()) {
            fs::remove_file(entry.path())?;
        }
    }

    for entry in fs::read_dir(&objects_dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.len() == 2
            && name.bytes().all(|byte| byte.is_ascii_hexdigit())
            && entry.file_type()?.is_dir()
        {
            fs::remove_dir_all(entry.path())?;
        }
    }

    Ok(())
}
