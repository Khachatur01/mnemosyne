//! The entry types a service offers. Every type is data an admin may change
//! or remove; a new service starts with [`seed_types`]. What the code does
//! differently for some entries hangs on a type's options, never on its name:
//! entries of a type with `due_dates` can be assigned, completed and get
//! reminders, and extraction proposes only `extractable` types.

use serde::{Deserialize, Serialize};

use crate::checked::{EntryTypeName, FolderName, Line};

/// One entry type, as stored in the service configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntryType {
    pub name: EntryTypeName,
    /// Where accepted entries of this type go by default.
    pub folder: FolderName,
    /// What the type is for; shown to people and to the extraction model.
    pub description: Line,
    /// Entries can have a due date and an assignee, be completed, and get
    /// reminders.
    #[serde(default)]
    pub due_dates: bool,
    /// Extraction from sources may propose it.
    #[serde(default = "extractable_by_default")]
    pub extractable: bool,
    /// Entries can carry a `remind` schedule (cron) that reminds their
    /// assignee, or the space's readers, each time it fires.
    #[serde(default)]
    pub schedules: bool,
}

fn extractable_by_default() -> bool {
    true
}

/// (name, folder, description, due dates, extractable, schedules)
const SEED_TYPES: [(&str, &str, &str, bool, bool, bool); 10] = [
    (
        "commitment",
        "commitments",
        "Someone will do something: who, what and by when.",
        true,
        true,
        false,
    ),
    (
        "decision",
        "decisions",
        "What was decided, and why.",
        false,
        true,
        false,
    ),
    (
        "person",
        "people",
        "Lasting facts about a person, such as role, relationship or how the owner knows them.",
        false,
        true,
        false,
    ),
    (
        "preference",
        "preferences",
        "What someone likes, dislikes, or wants done a certain way.",
        false,
        true,
        false,
    ),
    (
        "project",
        "projects",
        "The goal, scope or status of an ongoing effort.",
        false,
        true,
        false,
    ),
    (
        "event",
        "events",
        "Something that happened or is scheduled, with its date.",
        false,
        true,
        false,
    ),
    (
        "reference",
        "references",
        "Something worth finding again, such as a document, link, account or place.",
        false,
        true,
        false,
    ),
    (
        "concept",
        "concepts",
        "An idea or explanation worth keeping on its own.",
        false,
        true,
        false,
    ),
    (
        "sensitive",
        "sensitive",
        "Private material written by hand; never proposed by extraction.",
        false,
        false,
        false,
    ),
    (
        "routine",
        "routines",
        "Something done again and again on a schedule, such as watering plants or a weekly review.",
        false,
        true,
        true,
    ),
];

/// The types a new service starts with; all of them can be changed or removed.
pub fn seed_types() -> Vec<EntryType> {
    SEED_TYPES
        .iter()
        .map(
            |(name, folder, description, due_dates, extractable, schedules)| EntryType {
                name: EntryTypeName::new(name).expect("seed type name"),
                folder: FolderName::new(folder).expect("seed folder"),
                description: Line::new(description).expect("seed description"),
                due_dates: *due_dates,
                extractable: *extractable,
                schedules: *schedules,
            },
        )
        .collect()
}

/// Folders a type may not use: they hold the review inbox and the archive.
pub const RESERVED_FOLDERS: [&str; 2] = ["inbox", "archive"];

/// The types on offer, in the order the admin keeps them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryTypeCatalog {
    types: Vec<EntryType>,
}

impl EntryTypeCatalog {
    pub fn new(types: Vec<EntryType>) -> Self {
        Self { types }
    }

    pub fn types(&self) -> &[EntryType] {
        &self.types
    }

    pub fn get(&self, name: &str) -> Option<&EntryType> {
        self.types
            .iter()
            .find(|entry_type| entry_type.name.as_str() == name)
    }

    /// The default folder for an entry of `name`; types no longer offered
    /// (entries written before their type was removed) go to `notes`.
    pub fn folder_for(&self, name: &str) -> &str {
        self.get(name)
            .map(|entry_type| entry_type.folder.as_str())
            .unwrap_or("notes")
    }

    /// Whether entries of `name` are tracked by due date. Entries whose type
    /// was removed, or lost the option, are no longer tracked.
    pub fn has_due_dates(&self, name: &str) -> bool {
        self.get(name)
            .is_some_and(|entry_type| entry_type.due_dates)
    }

    /// Whether entries of `name` may carry a `remind` schedule.
    pub fn has_schedules(&self, name: &str) -> bool {
        self.get(name)
            .is_some_and(|entry_type| entry_type.schedules)
    }

    /// Types extraction may propose, in catalog order.
    pub fn extractable(&self) -> impl Iterator<Item = &EntryType> {
        self.types
            .iter()
            .filter(|entry_type| entry_type.extractable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn behaviour_follows_the_options_not_the_names() {
        let mut types = seed_types();
        types.retain(|entry_type| entry_type.name.as_str() != "commitment");
        types.push(EntryType {
            name: EntryTypeName::new("chore").unwrap(),
            folder: FolderName::new("chores").unwrap(),
            description: Line::new("Housework with a date").unwrap(),
            due_dates: true,
            extractable: true,
            schedules: false,
        });
        let catalog = EntryTypeCatalog::new(types);
        assert!(catalog.has_due_dates("chore"));
        assert!(!catalog.has_due_dates("commitment"), "removed");
        assert!(!catalog.has_due_dates("decision"));
        assert_eq!(catalog.folder_for("chore"), "chores");
        assert_eq!(catalog.folder_for("commitment"), "notes");
        let extractable: Vec<&str> = catalog
            .extractable()
            .map(|entry_type| entry_type.name.as_str())
            .collect();
        assert!(extractable.contains(&"chore"));
        assert!(!extractable.contains(&"sensitive"));
    }

    #[test]
    fn options_default_to_a_plain_extractable_type() {
        let entry_type: EntryType = serde_json::from_value(serde_json::json!({
            "name": "howto", "folder": "howtos", "description": "Steps"
        }))
        .unwrap();
        assert!(!entry_type.due_dates);
        assert!(entry_type.extractable);
    }
}
