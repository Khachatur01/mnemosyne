//! The entry types a service offers. Every type is data an admin may change
//! or remove; a new service starts with [`seed_types`]. What the code does
//! differently for some entries hangs on a type's options, never on its name:
//! extraction proposes only `extractable` types, `identifiable` types represent
//! stable-ID entities with alias resolution, and `tracked_fields` declares
//! fields with temporal history or match-key indexing.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::checked::{EntryTypeName, FieldName, FolderName, Line};

/// One tracked field specification on an [`EntryType`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrackedFieldSpec {
    pub name: FieldName,
    /// Record every value change over time in `entity_field_history`.
    #[serde(default)]
    pub track_history: bool,
    /// Index this field's value into `entity_aliases` (`alias_kind = 'match_field'`).
    #[serde(default)]
    pub match_key: bool,
}

/// One entry type, as stored in the service configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "EntryTypeFields")]
pub struct EntryType {
    pub name: EntryTypeName,
    /// Where exported entries of this type go by default.
    pub folder: FolderName,
    /// What the type is for; shown to people and to the extraction model.
    pub description: Line,
    /// Extraction from sources may propose it.
    #[serde(default = "extractable_by_default")]
    pub extractable: bool,
    /// Entries of this type are identifiable entities (`is_entity = 1`) with
    /// alias resolution and merge support.
    #[serde(default)]
    pub identifiable: bool,
    /// Fields on this type that get temporal history or match-key indexing.
    #[serde(default)]
    pub tracked_fields: Vec<TrackedFieldSpec>,
}

/// Alias matching the v2 architecture terminology.
pub type EntryTypeDefinition = EntryType;

/// Type names reserved by the service itself.
pub const RESERVED_TYPE_NAMES: [&str; 1] = ["index"];

/// The wire form of [`EntryType`], before its rules are checked.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EntryTypeFields {
    name: EntryTypeName,
    folder: FolderName,
    description: Line,
    #[serde(default = "extractable_by_default")]
    extractable: bool,
    #[serde(default)]
    identifiable: bool,
    #[serde(default)]
    tracked_fields: Vec<TrackedFieldSpec>,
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
        let mut seen = BTreeSet::new();
        for spec in &fields.tracked_fields {
            if !seen.insert(spec.name.as_str()) {
                return Err(format!(
                    "tracked field `{}` is listed twice on entry type `{}`",
                    spec.name, fields.name
                ));
            }
        }
        Ok(Self {
            name: fields.name,
            folder: fields.folder,
            description: fields.description,
            extractable: fields.extractable,
            identifiable: fields.identifiable,
            tracked_fields: fields.tracked_fields,
        })
    }
}

/// An entry type as stored settings hold it, including the options of
/// earlier builds (`due_dates`, `schedules`), which are read and dropped.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredEntryType {
    name: EntryTypeName,
    folder: FolderName,
    description: Line,
    #[serde(default = "extractable_by_default")]
    extractable: bool,
    #[serde(default)]
    identifiable: bool,
    #[serde(default)]
    tracked_fields: Vec<TrackedFieldSpec>,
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
            identifiable: stored.identifiable,
            tracked_fields: stored.tracked_fields,
        }
    }
}

fn extractable_by_default() -> bool {
    true
}

struct SeedTypeSpec {
    name: &'static str,
    folder: &'static str,
    description: &'static str,
    extractable: bool,
    identifiable: bool,
    tracked_fields: &'static [(&'static str, bool, bool)],
}

const SEED_TYPES: [SeedTypeSpec; 11] = [
    SeedTypeSpec {
        name: "person",
        folder: "people",
        description: "Lasting facts about a person, such as role, relationship or how the owner knows them.",
        extractable: true,
        identifiable: true,
        tracked_fields: &[
            ("phone", true, true),
            ("email", true, true),
            ("organization", true, true),
            ("org", true, true),
            ("role", true, true),
            ("address", true, false),
        ],
    },
    SeedTypeSpec {
        name: "organization",
        folder: "organizations",
        description: "A company, team, institution or community.",
        extractable: true,
        identifiable: true,
        tracked_fields: &[
            ("domain", false, true),
            ("website", false, true),
            ("address", true, false),
        ],
    },
    SeedTypeSpec {
        name: "project",
        folder: "projects",
        description: "The goal, scope or status of an ongoing effort.",
        extractable: true,
        identifiable: true,
        tracked_fields: &[("code", false, true), ("repo", false, true)],
    },
    SeedTypeSpec {
        name: "place",
        folder: "places",
        description: "A physical location, venue or address worth remembering.",
        extractable: true,
        identifiable: true,
        tracked_fields: &[("address", true, true)],
    },
    SeedTypeSpec {
        name: "asset",
        folder: "assets",
        description: "An owned item, vehicle, device, account or property.",
        extractable: true,
        identifiable: true,
        tracked_fields: &[("serial", false, true), ("location", true, false)],
    },
    SeedTypeSpec {
        name: "decision",
        folder: "decisions",
        description: "What was decided, and why.",
        extractable: true,
        identifiable: false,
        tracked_fields: &[],
    },
    SeedTypeSpec {
        name: "preference",
        folder: "preferences",
        description: "What someone likes, dislikes, or wants done a certain way.",
        extractable: true,
        identifiable: false,
        tracked_fields: &[],
    },
    SeedTypeSpec {
        name: "concept",
        folder: "concepts",
        description: "An idea or explanation worth keeping on its own.",
        extractable: true,
        identifiable: false,
        tracked_fields: &[],
    },
    SeedTypeSpec {
        name: "event",
        folder: "events",
        description: "Something that happened or is scheduled, with its date.",
        extractable: true,
        identifiable: false,
        tracked_fields: &[],
    },
    SeedTypeSpec {
        name: "reference",
        folder: "references",
        description: "Something worth finding again, such as a document, link or procedure.",
        extractable: true,
        identifiable: false,
        tracked_fields: &[],
    },
    SeedTypeSpec {
        name: "sensitive",
        folder: "sensitive",
        description: "Private material written by hand; never proposed by extraction.",
        extractable: false,
        identifiable: false,
        tracked_fields: &[],
    },
];

/// The types a new service starts with; all of them can be changed or removed.
pub fn seed_types() -> Vec<EntryType> {
    SEED_TYPES
        .iter()
        .map(|spec| EntryType {
            name: EntryTypeName::new(spec.name).expect("seed type name"),
            folder: FolderName::new(spec.folder).expect("seed folder"),
            description: Line::new(spec.description).expect("seed description"),
            extractable: spec.extractable,
            identifiable: spec.identifiable,
            tracked_fields: spec
                .tracked_fields
                .iter()
                .map(|&(field_name, track_history, match_key)| TrackedFieldSpec {
                    name: FieldName::new(field_name).expect("seed field name"),
                    track_history,
                    match_key,
                })
                .collect(),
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
    /// go to `notes`.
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
        assert!(
            types
                .iter()
                .find(|t| t.name.as_str() == "person")
                .unwrap()
                .identifiable
        );
        assert!(
            !types
                .iter()
                .find(|t| t.name.as_str() == "decision")
                .unwrap()
                .identifiable
        );

        types.retain(|entry_type| entry_type.name.as_str() != "decision");
        types.push(EntryType {
            name: EntryTypeName::new("chore").unwrap(),
            folder: FolderName::new("chores").unwrap(),
            description: Line::new("Housework with a date").unwrap(),
            extractable: true,
            identifiable: false,
            tracked_fields: Vec::new(),
        });
        let catalog = EntryTypeCatalog::new(types);
        assert_eq!(catalog.folder_for("chore"), "chores");
        assert_eq!(catalog.folder_for("decision"), "notes");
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
        assert!(!entry_type.identifiable);
        assert!(entry_type.tracked_fields.is_empty());

        let tracked: EntryType = serde_json::from_value(serde_json::json!({
            "name": "contact",
            "folder": "contacts",
            "description": "External contact",
            "identifiable": true,
            "tracked_fields": [
                { "name": "phone", "track_history": true, "match_key": true }
            ]
        }))
        .unwrap();
        assert!(tracked.identifiable);
        assert_eq!(tracked.tracked_fields.len(), 1);
        assert!(tracked.tracked_fields[0].track_history);
        assert!(tracked.tracked_fields[0].match_key);

        assert!(
            serde_json::from_value::<EntryType>(serde_json::json!({
                "name": "dup",
                "folder": "dups",
                "description": "Dup field",
                "tracked_fields": [
                    { "name": "phone" },
                    { "name": "phone" }
                ]
            }))
            .is_err(),
            "duplicate tracked field names must be rejected"
        );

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
        assert_eq!(
            serde_json::to_value(&earlier).unwrap(),
            serde_json::json!({
                "name": "chore",
                "folder": "chores",
                "description": "Housework",
                "extractable": true,
                "identifiable": false,
                "tracked_fields": []
            })
        );
    }
}
