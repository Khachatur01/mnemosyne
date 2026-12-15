//! Where proposals live in a space and which frontmatter keys describe them.

use std::collections::BTreeSet;

use memory_core::EntryKind;
use memory_store::{EntryPath, SpaceRepository};

use crate::error::IngestError;

pub const INBOX_FOLDER: &str = "inbox/";
pub const ARCHIVE_FOLDER: &str = "archive/";

/// Frontmatter keys the service writes besides the typed OKF fields.
pub mod keys {
    pub const ATTRIBUTION: &str = "attribution";
    pub const DUE: &str = "due";
    pub const TARGET_PATH: &str = "x-target-path";
    pub const REVIEWED_BY: &str = "reviewed_by";
    /// Verbatim passages from the source that support the entry.
    pub const QUOTES: &str = "quotes";
    pub const SPEAKER: &str = "speaker";
    pub const CONFIDENCE: &str = "confidence";
    /// `provider/model` that extracted the entry.
    pub const EXTRACTED_BY: &str = "extracted_by";
    /// Paths of entries this one contradicts.
    pub const CONFLICTS_WITH: &str = "conflicts_with";
    /// On a contested entry: the entries that contradict it.
    pub const CONTESTED_BY: &str = "contested_by";
    /// Path of an existing entry this proposal adds to or updates.
    pub const REFINES: &str = "refines";
    /// On a merged inbox entry: where its content went.
    pub const MERGED_INTO: &str = "merged_into";
    /// On a commitment: the date it was done (`YYYY-MM-DD`).
    pub const COMPLETED: &str = "completed";
    /// On a commitment: principal id or display name it is assigned to;
    /// only they get reminders. Without it, every subscribed reader does.
    pub const ASSIGNEE: &str = "assignee";
}

/// Typed fields that callers may not set through free-form `extra`.
pub const RESERVED_KEYS: [&str; 6] = [
    "type",
    "title",
    "status",
    "stale_after",
    "sources",
    "author",
];

pub fn default_folder_for_type(entry_type: &str) -> &'static str {
    match EntryKind::from_type_str(entry_type) {
        EntryKind::Commitment => "commitments",
        EntryKind::Decision => "decisions",
        EntryKind::Person => "people",
        EntryKind::Preference => "preferences",
        EntryKind::Project => "projects",
        EntryKind::Event => "events",
        EntryKind::Reference => "references",
        EntryKind::Concept => "concepts",
        EntryKind::Sensitive => "sensitive",
        EntryKind::Custom(_) => "notes",
    }
}

const MAX_SLUG_CHARS: usize = 48;

/// Lowercase file-name slug. Letters and digits of any script are kept, so a
/// title in Armenian or Cyrillic yields a readable name rather than `entry`.
pub fn slugify(title: &str) -> String {
    let mut slug = String::new();
    let mut char_count = 0usize;
    let mut previous_was_dash = false;
    for character in title.chars() {
        if character.is_alphanumeric() {
            for lowered in character.to_lowercase() {
                slug.push(lowered);
                char_count += 1;
            }
            previous_was_dash = false;
        } else if !slug.is_empty() && !previous_was_dash {
            slug.push('-');
            char_count += 1;
            previous_was_dash = true;
        }
        if char_count >= MAX_SLUG_CHARS {
            break;
        }
    }
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "entry".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// A path an accepted entry may live at: not the root index, not in the inbox
/// or the archive.
pub fn validate_promoted_path(raw_path: &str) -> Result<EntryPath, IngestError> {
    let entry_path = EntryPath::new(raw_path)?;
    if entry_path.as_str() == "index.md"
        || entry_path.as_str().starts_with(INBOX_FOLDER)
        || entry_path.as_str().starts_with(ARCHIVE_FOLDER)
    {
        return Err(IngestError::InvalidProposal(format!(
            "target path `{entry_path}` cannot be `index.md` or inside `inbox/` or `archive/`"
        )));
    }
    Ok(entry_path)
}

pub fn resolve_target_path(
    entry_type: &str,
    title: &str,
    explicit_target: Option<&str>,
) -> Result<EntryPath, IngestError> {
    if let Some(raw_target) = explicit_target
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        return validate_promoted_path(raw_target);
    }
    let folder = default_folder_for_type(entry_type);
    Ok(EntryPath::new(&format!("{folder}/{}.md", slugify(title)))?)
}

/// A free `inbox/<stem>[-n].md` path, skipping files on disk and paths
/// already `reserved` by the same batch.
pub fn allocate_inbox_path(
    repository: &SpaceRepository,
    target_path: &EntryPath,
    reserved: &BTreeSet<EntryPath>,
) -> Result<EntryPath, IngestError> {
    let file_name = target_path
        .as_str()
        .rsplit('/')
        .next()
        .unwrap_or("entry.md");
    let stem = file_name.strip_suffix(".md").unwrap_or(file_name);
    let is_free = |candidate: &EntryPath| {
        !reserved.contains(candidate) && !repository.root().join(candidate.to_path_buf()).exists()
    };

    let first_candidate = EntryPath::new(&format!("{INBOX_FOLDER}{stem}.md"))?;
    if is_free(&first_candidate) {
        return Ok(first_candidate);
    }
    for suffix in 2..10_000usize {
        let candidate = EntryPath::new(&format!("{INBOX_FOLDER}{stem}-{suffix}.md"))?;
        if is_free(&candidate) {
            return Ok(candidate);
        }
    }
    Err(IngestError::InvalidProposal(
        "unable to allocate a unique inbox file name".to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_keep_non_latin_letters() {
        assert_eq!(slugify("Send the Q4 report!"), "send-the-q4-report");
        assert_eq!(slugify("Հանդիպում Արամի հետ"), "հանդիպում-արամի-հետ");
        assert_eq!(slugify("?!"), "entry");
        assert!(slugify(&"long ".repeat(40)).chars().count() <= MAX_SLUG_CHARS);
    }

    #[test]
    fn promoted_paths_stay_out_of_inbox_and_archive() {
        for forbidden in ["index.md", "inbox/a.md", "archive/a.md", "../a.md"] {
            assert!(validate_promoted_path(forbidden).is_err(), "{forbidden}");
        }
        assert_eq!(
            resolve_target_path("commitment", "Call Anna", None)
                .unwrap()
                .as_str(),
            "commitments/call-anna.md"
        );
    }
}
