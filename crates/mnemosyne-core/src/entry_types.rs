//! The entry types a service offers: the built-in ones, whose behaviour the
//! code relies on (commitments get reminders, sensitive entries are never
//! extracted), and custom ones an admin adds with their own folder.

use serde::{Deserialize, Serialize};

use crate::checked::{EntryTypeName, FolderName, Line};

/// A custom entry type, as stored in the service configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomEntryType {
    pub name: EntryTypeName,
    /// Where accepted entries of this type go by default.
    pub folder: FolderName,
    /// What the type is for; shown to people and to the extraction model.
    pub description: Line,
}

/// One entry type with everything callers need to know about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryTypeDefinition {
    pub name: EntryTypeName,
    pub folder: FolderName,
    pub description: String,
    /// Built-in types cannot be removed or redefined.
    pub builtin: bool,
    /// Whether extraction from sources may propose it.
    pub extractable: bool,
}

const BUILTIN_TYPES: [(&str, &str, &str, bool); 9] = [
    (
        "commitment",
        "commitments",
        "Someone will do something: who, what and by when. Commitments with a due date get reminders.",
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
];

/// Folders a type may not use: they hold the review inbox and the archive.
pub const RESERVED_FOLDERS: [&str; 2] = ["inbox", "archive"];

/// The built-in types followed by the custom ones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryTypeCatalog {
    types: Vec<EntryTypeDefinition>,
}

impl Default for EntryTypeCatalog {
    fn default() -> Self {
        Self::with_custom(&[])
    }
}

impl EntryTypeCatalog {
    /// The built-ins plus `custom`. Custom types that clash with a built-in
    /// name are skipped; configuration validation refuses them earlier.
    pub fn with_custom(custom: &[CustomEntryType]) -> Self {
        let mut types: Vec<EntryTypeDefinition> = BUILTIN_TYPES
            .iter()
            .map(
                |(name, folder, description, extractable)| EntryTypeDefinition {
                    name: EntryTypeName::new(name).expect("built-in type name"),
                    folder: FolderName::new(folder).expect("built-in folder"),
                    description: (*description).to_owned(),
                    builtin: true,
                    extractable: *extractable,
                },
            )
            .collect();
        for custom_type in custom {
            if Self::is_builtin(custom_type.name.as_str()) {
                continue;
            }
            types.push(EntryTypeDefinition {
                name: custom_type.name.clone(),
                folder: custom_type.folder.clone(),
                description: custom_type.description.to_string(),
                builtin: false,
                extractable: true,
            });
        }
        Self { types }
    }

    pub fn is_builtin(name: &str) -> bool {
        BUILTIN_TYPES.iter().any(|(builtin, ..)| *builtin == name)
    }

    pub fn types(&self) -> &[EntryTypeDefinition] {
        &self.types
    }

    pub fn get(&self, name: &str) -> Option<&EntryTypeDefinition> {
        self.types
            .iter()
            .find(|definition| definition.name.as_str() == name)
    }

    /// The default folder for an entry of `name`; types no longer offered
    /// (entries written before a custom type was removed) go to `notes`.
    pub fn folder_for(&self, name: &str) -> &str {
        self.get(name)
            .map(|definition| definition.folder.as_str())
            .unwrap_or("notes")
    }

    /// Types extraction may propose, in catalog order.
    pub fn extractable(&self) -> impl Iterator<Item = &EntryTypeDefinition> {
        self.types
            .iter()
            .filter(|definition| definition.extractable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn custom(name: &str, folder: &str) -> CustomEntryType {
        CustomEntryType {
            name: EntryTypeName::new(name).unwrap(),
            folder: FolderName::new(folder).unwrap(),
            description: Line::new("Step-by-step instructions").unwrap(),
        }
    }

    #[test]
    fn builtins_come_first_and_custom_types_add_folders() {
        let catalog =
            EntryTypeCatalog::with_custom(&[custom("howto", "howtos"), custom("commitment", "x")]);
        assert_eq!(
            catalog.types().len(),
            10,
            "a clash with a built-in is skipped"
        );
        assert_eq!(catalog.folder_for("commitment"), "commitments");
        assert_eq!(catalog.folder_for("howto"), "howtos");
        assert_eq!(catalog.folder_for("removed-type"), "notes");
        assert!(!catalog.get("howto").unwrap().builtin);
        assert!(EntryTypeCatalog::is_builtin("person"));
        let extractable: Vec<&str> = catalog
            .extractable()
            .map(|definition| definition.name.as_str())
            .collect();
        assert!(extractable.contains(&"howto"));
        assert!(!extractable.contains(&"sensitive"));
    }
}
