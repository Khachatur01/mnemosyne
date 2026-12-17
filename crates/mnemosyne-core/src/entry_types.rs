//! The entry types a service offers. Every type is data an admin may change
//! or remove; a new service starts with [`seed_types`]. What the code does
//! differently for some entries hangs on a type's options, never on its name:
//! extraction proposes only `extractable` types. Types live apart from the
//! service's own names: their folders sit under the vault's `entries/`, and
//! no type takes a [`RESERVED_TYPE_NAMES`] name.

use serde::{Deserialize, Serialize};

use crate::checked::{EntryTypeName, FolderName, Line};

/// One entry type, as stored in the service configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "EntryTypeFields")]
pub struct EntryType {
    pub name: EntryTypeName,
    /// Where accepted entries of this type go by default.
    pub folder: FolderName,
    /// What the type is for; shown to people and to the extraction model.
    pub description: Line,
    /// Extraction from sources may propose it.
    #[serde(default = "extractable_by_default")]
    pub extractable: bool,
}

/// Type names the service gives its own files: the vault's root
/// `index.md` has type `index`.
pub const RESERVED_TYPE_NAMES: [&str; 1] = ["index"];

/// The wire form of [`EntryType`], before its name is checked.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EntryTypeFields {
    name: EntryTypeName,
    folder: FolderName,
    description: Line,
    #[serde(default = "extractable_by_default")]
    extractable: bool,
}

impl TryFrom<EntryTypeFields> for EntryType {
    type Error = String;

    fn try_from(fields: EntryTypeFields) -> Result<Self, Self::Error> {
        if RESERVED_TYPE_NAMES.contains(&fields.name.as_str()) {
            return Err(format!(
                "`{}` is the service's own type name; choose another",
                fields.name
            ));
        }
        Ok(Self {
            name: fields.name,
            folder: fields.folder,
            description: fields.description,
            extractable: fields.extractable,
        })
    }
}

/// An entry type as stored settings hold it, including the options of
/// earlier builds (`due_dates`, `schedules`), which are read and dropped:
/// due dates and schedules are reminders now.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredEntryType {
    name: EntryTypeName,
    folder: FolderName,
    description: Line,
    #[serde(default = "extractable_by_default")]
    extractable: bool,
    #[serde(default, rename = "due_dates")]
    _due_dates: bool,
    #[serde(default, rename = "schedules")]
    _schedules: bool,
}

impl From<StoredEntryType> for EntryType {
    fn from(stored: StoredEntryType) -> Self {
        Self {
            name: stored.name,
            folder: stored.folder,
            description: stored.description,
            extractable: stored.extractable,
        }
    }
}

fn extractable_by_default() -> bool {
    true
}

/// (name, folder, description, extractable)
const SEED_TYPES: [(&str, &str, &str, bool); 10] = [
    (
        "commitment",
        "commitments",
        "Someone will do something: who, what and by when.",
        true,
    ),
    ("decision", "decisions", "What was decided, and why.", true),
    (
        "person",
        "people",
        "Lasting facts about a person, such as role, relationship or how the owner knows them.",
        true,
    ),
    (
        "preference",
        "preferences",
        "What someone likes, dislikes, or wants done a certain way.",
        true,
    ),
    (
        "project",
        "projects",
        "The goal, scope or status of an ongoing effort.",
        true,
    ),
    (
        "event",
        "events",
        "Something that happened or is scheduled, with its date.",
        true,
    ),
    (
        "reference",
        "references",
        "Something worth finding again, such as a document, link, account or place.",
        true,
    ),
    (
        "concept",
        "concepts",
        "An idea or explanation worth keeping on its own.",
        true,
    ),
    (
        "sensitive",
        "sensitive",
        "Private material written by hand; never proposed by extraction.",
        false,
    ),
    (
        "routine",
        "routines",
        "Something done again and again on a schedule, such as watering plants or a weekly review.",
        true,
    ),
];

/// The types a new service starts with; all of them can be changed or removed.
pub fn seed_types() -> Vec<EntryType> {
    SEED_TYPES
        .iter()
        .map(|(name, folder, description, extractable)| EntryType {
            name: EntryTypeName::new(name).expect("seed type name"),
            folder: FolderName::new(folder).expect("seed folder"),
            description: Line::new(description).expect("seed description"),
            extractable: *extractable,
        })
        .collect()
}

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
            extractable: true,
        });
        let catalog = EntryTypeCatalog::new(types);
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
        assert!(entry_type.extractable);
        // Options of earlier builds are read and dropped.
        let earlier: StoredEntryType = serde_json::from_value(serde_json::json!({
            "name": "chore", "folder": "chores", "description": "Housework",
            "due_dates": true, "schedules": false
        }))
        .unwrap();
        let earlier = EntryType::from(earlier);
        assert!(
            serde_json::from_value::<EntryType>(serde_json::json!({
                "name": "chore", "folder": "chores", "description": "Housework", "due_dates": true
            }))
            .is_err(),
            "a new type has no such option"
        );
        assert!(
            serde_json::from_value::<EntryType>(serde_json::json!({
                "name": "index", "folder": "indexes", "description": "Lists"
            }))
            .is_err(),
            "the root index's type is the service's own"
        );
        // Any folder will do: type folders live under `entries/`.
        assert!(
            serde_json::from_value::<EntryType>(serde_json::json!({
                "name": "box", "folder": "inbox", "description": "Things in a box"
            }))
            .is_ok()
        );
        assert_eq!(
            serde_json::to_value(&earlier).unwrap(),
            serde_json::json!({ "name": "chore", "folder": "chores", "description": "Housework", "extractable": true })
        );
    }
}
