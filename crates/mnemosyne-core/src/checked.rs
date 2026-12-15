//! Values that are checked once, when they are made (or deserialized), so
//! code holding one never has to wonder whether it is valid.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

const MAX_NAME_LENGTH: usize = 64;
const MAX_LINE_LENGTH: usize = 300;

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum CheckedValueError {
    #[error(
        "{kind} `{value}`: use 1-64 lowercase letters, digits, `-`, `_` or `.`, starting with a letter or digit"
    )]
    InvalidName { kind: &'static str, value: String },
    #[error("{0} cannot be empty")]
    Empty(&'static str),
    #[error("{kind} is longer than {limit} characters")]
    TooLong { kind: &'static str, limit: usize },
    #[error("{0} must be one line")]
    MultiLine(&'static str),
    #[error("{kind} must be between 0 and 1, got {value}")]
    OutOfRange { kind: &'static str, value: f64 },
    #[error("`{0}` is not an http:// or https:// URL with a host")]
    InvalidUrl(String),
    #[error("`{0}` is not an email address")]
    InvalidEmail(String),
}

fn is_valid_name(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_NAME_LENGTH
        && text
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && text.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '-' | '_' | '.')
        })
}

/// Declares a lowercase identifier type: a distinct type per kind, so a
/// token id can never be passed where a principal id is expected.
macro_rules! checked_name {
    ($(#[$meta:meta])* $name:ident, $kind:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            pub fn new(raw: &str) -> Result<Self, CheckedValueError> {
                if is_valid_name(raw) {
                    Ok(Self(raw.to_owned()))
                } else {
                    Err(CheckedValueError::InvalidName {
                        kind: $kind,
                        value: raw.to_owned(),
                    })
                }
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(&self.0)
            }
        }

        impl FromStr for $name {
            type Err = CheckedValueError;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                Self::new(text)
            }
        }

        impl TryFrom<String> for $name {
            type Error = CheckedValueError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                Self::new(&value)
            }
        }

        impl From<$name> for String {
            fn from(name: $name) -> Self {
                name.0
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }
    };
}

checked_name!(
    /// A user or agent, as named in memberships, tokens, git history and the audit log.
    PrincipalId,
    "principal id"
);
checked_name!(
    /// A bearer token's public name (never its secret).
    TokenId,
    "token id"
);
checked_name!(
    /// A configured model provider.
    ProviderName,
    "provider name"
);
checked_name!(
    /// A configured reminder delivery channel.
    ChannelName,
    "channel name"
);
checked_name!(
    /// An entry type, as in the `type` frontmatter field.
    EntryTypeName,
    "entry type"
);
checked_name!(
    /// A top-level folder of a space repository.
    FolderName,
    "folder name"
);

/// An absolute `http://` or `https://` URL with a host, without spaces.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct HttpUrl(String);

impl HttpUrl {
    pub fn new(raw: &str) -> Result<Self, CheckedValueError> {
        let trimmed = raw.trim();
        let rest = trimmed
            .strip_prefix("https://")
            .or_else(|| trimmed.strip_prefix("http://"));
        let host = rest.map(|rest| rest.split(['/', '?', '#']).next().unwrap_or_default());
        let valid = host.is_some_and(|host| !host.is_empty() && !host.starts_with(':'))
            && !trimmed
                .chars()
                .any(|character| character.is_whitespace() || character.is_control());
        if valid {
            Ok(Self(trimmed.to_owned()))
        } else {
            Err(CheckedValueError::InvalidUrl(raw.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for HttpUrl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl TryFrom<String> for HttpUrl {
    type Error = CheckedValueError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<HttpUrl> for String {
    fn from(url: HttpUrl) -> Self {
        url.0
    }
}

/// An email address as git records it: `local@domain`, no spaces or angle brackets.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct EmailAddress(String);

impl EmailAddress {
    pub fn new(raw: &str) -> Result<Self, CheckedValueError> {
        let trimmed = raw.trim();
        let valid = trimmed.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && !domain.is_empty() && !domain.contains('@')
        }) && trimmed.len() <= 254
            && !trimmed
                .chars()
                .any(|character| character.is_whitespace() || matches!(character, '<' | '>' | ','));
        if valid {
            Ok(Self(trimmed.to_owned()))
        } else {
            Err(CheckedValueError::InvalidEmail(raw.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for EmailAddress {
    type Error = CheckedValueError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<EmailAddress> for String {
    fn from(email: EmailAddress) -> Self {
        email.0
    }
}

/// Text that is not blank, has no surrounding whitespace and fits on one
/// line: titles, display names, source references.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Line(String);

impl Line {
    pub fn new(raw: &str) -> Result<Self, CheckedValueError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(CheckedValueError::Empty("text"));
        }
        if trimmed.contains(['\n', '\r']) {
            return Err(CheckedValueError::MultiLine("text"));
        }
        if trimmed.chars().count() > MAX_LINE_LENGTH {
            return Err(CheckedValueError::TooLong {
                kind: "text",
                limit: MAX_LINE_LENGTH,
            });
        }
        Ok(Self(trimmed.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Line {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl TryFrom<String> for Line {
    type Error = CheckedValueError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<Line> for String {
    fn from(line: Line) -> Self {
        line.0
    }
}

/// Text that is not blank: entry bodies and source material. Lines are kept
/// as written; trailing whitespace is trimmed.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Text(String);

impl Text {
    pub fn new(raw: &str) -> Result<Self, CheckedValueError> {
        if raw.trim().is_empty() {
            return Err(CheckedValueError::Empty("text"));
        }
        Ok(Self(raw.trim_end().to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

impl TryFrom<String> for Text {
    type Error = CheckedValueError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<Text> for String {
    fn from(text: Text) -> Self {
        text.0
    }
}

/// A number from 0 to 1 inclusive: a similarity or confidence threshold.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct Fraction(f64);

impl Fraction {
    pub fn new(value: f64) -> Result<Self, CheckedValueError> {
        if (0.0..=1.0).contains(&value) {
            Ok(Self(value))
        } else {
            Err(CheckedValueError::OutOfRange {
                kind: "fraction",
                value,
            })
        }
    }

    pub fn get(self) -> f64 {
        self.0
    }
}

impl TryFrom<f64> for Fraction {
    type Error = CheckedValueError;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<Fraction> for f64 {
    fn from(fraction: Fraction) -> Self {
        fraction.0
    }
}

impl fmt::Display for Fraction {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_lowercase_identifiers_of_their_own_kind() {
        assert!(PrincipalId::new("anna").is_ok());
        assert!(TokenId::new("anna-phone.2").is_ok());
        assert!(ProviderName::new("local_ollama").is_ok());
        for bad in ["", "Anna", "-x", ".x", "a b", "a/b", "ä", &"x".repeat(65)] {
            assert!(ChannelName::new(bad).is_err(), "{bad:?}");
        }
        let parsed: Result<PrincipalId, _> = serde_json::from_str("\"Not Valid\"");
        assert!(parsed.is_err());
        assert_eq!(
            serde_json::to_string(&TokenId::new("t1").unwrap()).unwrap(),
            "\"t1\""
        );
    }

    #[test]
    fn lines_and_fractions_reject_what_they_cannot_hold() {
        assert_eq!(
            Line::new("  Renew passport ").unwrap().as_str(),
            "Renew passport"
        );
        assert!(Line::new("   ").is_err());
        assert!(Line::new("two\nlines").is_err());
        assert!(Line::new(&"x".repeat(301)).is_err());
        assert!(Fraction::new(0.95).is_ok());
        assert!(Fraction::new(1.5).is_err());
        assert!(Fraction::new(f64::NAN).is_err());
        assert!(serde_json::from_str::<Fraction>("-0.1").is_err());
        assert!(HttpUrl::new("https://hooks.example.org/mnemosyne?x=1").is_ok());
        for bad in [
            "ftp://x",
            "https://",
            "http://:80",
            "https://a b",
            "example.org",
        ] {
            assert!(HttpUrl::new(bad).is_err(), "{bad}");
        }
        assert!(EmailAddress::new("mnemosyne@rogstrix").is_ok());
        for bad in ["memory", "@x", "a@", "a b@c", "<a@b>", "a@b@c"] {
            assert!(EmailAddress::new(bad).is_err(), "{bad}");
        }
    }
}
