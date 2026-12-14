use std::fmt;

/// Classification of an OKF entry (`type` frontmatter field).
///
/// Known variants drive structured queries (commitments, staleness, sensitive
/// handling), while `Custom` preserves any unrecognized OKF type permissively.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum EntryKind {
    Commitment,
    Decision,
    Person,
    Preference,
    Project,
    Event,
    Reference,
    Concept,
    Sensitive,
    Custom(String),
}

impl EntryKind {
    pub fn from_type_str(value: &str) -> Self {
        match value {
            "commitment" => Self::Commitment,
            "decision" => Self::Decision,
            "person" => Self::Person,
            "preference" => Self::Preference,
            "project" => Self::Project,
            "event" => Self::Event,
            "reference" => Self::Reference,
            "concept" => Self::Concept,
            "sensitive" => Self::Sensitive,
            other => Self::Custom(other.to_owned()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Commitment => "commitment",
            Self::Decision => "decision",
            Self::Person => "person",
            Self::Preference => "preference",
            Self::Project => "project",
            Self::Event => "event",
            Self::Reference => "reference",
            Self::Concept => "concept",
            Self::Sensitive => "sensitive",
            Self::Custom(custom) => custom.as_str(),
        }
    }
}

impl fmt::Display for EntryKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_and_custom_types_round_trip() {
        for raw in [
            "commitment",
            "decision",
            "person",
            "preference",
            "project",
            "event",
            "reference",
            "concept",
            "sensitive",
            "howto",
        ] {
            let parsed = EntryKind::from_type_str(raw);
            assert_eq!(parsed.as_str(), raw);
        }
        assert_eq!(
            EntryKind::from_type_str("howto"),
            EntryKind::Custom("howto".to_owned())
        );
    }
}
