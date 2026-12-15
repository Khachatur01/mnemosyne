use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

const MAX_SPACE_ID_LENGTH: usize = 64;

/// Validated identifier for a knowledge space (`[a-z0-9][a-z0-9_-]*`, up to 64 characters).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SpaceId(String);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SpaceIdError {
    #[error("space id cannot be empty")]
    Empty,
    #[error("space id exceeds {MAX_SPACE_ID_LENGTH} characters")]
    TooLong,
    #[error(
        "space id `{0}` must start with lowercase ASCII alphanumeric and contain only `[a-z0-9_-]`"
    )]
    InvalidCharacters(String),
}

impl SpaceId {
    pub fn new(raw: &str) -> Result<Self, SpaceIdError> {
        if raw.is_empty() {
            return Err(SpaceIdError::Empty);
        }
        if raw.len() > MAX_SPACE_ID_LENGTH {
            return Err(SpaceIdError::TooLong);
        }
        let mut chars = raw.chars();
        let first = chars.next().expect("non-empty checked above");
        if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
            return Err(SpaceIdError::InvalidCharacters(raw.to_owned()));
        }
        if !chars.all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || character == '-'
                || character == '_'
        }) {
            return Err(SpaceIdError::InvalidCharacters(raw.to_owned()));
        }
        Ok(Self(raw.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SpaceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for SpaceId {
    type Err = SpaceIdError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::new(text)
    }
}

impl TryFrom<String> for SpaceId {
    type Error = SpaceIdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<SpaceId> for String {
    fn from(space_id: SpaceId) -> Self {
        space_id.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_clean_slugs() {
        for valid in ["private", "team-alpha", "family_2026", "u1"] {
            assert_eq!(SpaceId::new(valid).unwrap().as_str(), valid);
        }
    }

    #[test]
    fn rejects_invalid_space_ids() {
        for invalid in [
            "",
            "-leading",
            "_leading",
            "Upper",
            "has/slash",
            "has space",
            "..",
        ] {
            assert!(
                SpaceId::new(invalid).is_err(),
                "`{invalid}` must be rejected"
            );
        }
        let oversized = "a".repeat(MAX_SPACE_ID_LENGTH + 1);
        assert_eq!(SpaceId::new(&oversized), Err(SpaceIdError::TooLong));
    }
}
