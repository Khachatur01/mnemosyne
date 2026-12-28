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
    #[error("`{0}` is not a valid entry id (`ent_<26-char-ulid>`)")]
    InvalidEntryId(String),
    #[error("`{0}` is not a valid entry slug")]
    InvalidEntrySlug(String),
    #[error(
        "`{0}` is not a valid field name (use 1-64 lowercase letters, digits, `-` or `_`, starting with a letter or digit)"
    )]
    InvalidFieldName(String),
    #[error("`{0}` is not a valid attachment reference (`attachment:<64-hex-sha256>`)")]
    InvalidAttachmentRef(String),
    #[error("`{0}` is not a valid changeset id (`chg_<26-char-ulid>`)")]
    InvalidChangeSetId(String),
    #[error("`{0}` is not a valid row id (`row_<26-char-ulid>`)")]
    InvalidRowId(String),
    #[error("`{0}` is not a valid trigger id (`trg_<26-char-ulid>`)")]
    InvalidTriggerId(String),
    #[error(
        "invalid table slug `{0}`: must match ^[a-z][a-z0-9_-]{{0,62}}$ (1-63 lowercase ASCII chars, starting with a-z)"
    )]
    InvalidTableSlug(String),
    #[error("invalid column name `{name}`: {reason}")]
    InvalidColumnName { name: String, reason: &'static str },
    #[error(
        "`{0}` is not a valid temporary reference (must start with `$` followed by 1-63 lowercase letters, digits, `-` or `_`, starting with a-z)"
    )]
    InvalidTempRef(String),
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
    /// A top-level folder of the vault.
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

const CROCKFORD_ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
const ENTRY_ID_PREFIX: &str = "ent_";
const CHANGESET_ID_PREFIX: &str = "chg_";
const ROW_ID_PREFIX: &str = "row_";
const TRIGGER_ID_PREFIX: &str = "trg_";
const ULID_LEN: usize = 26;
const MAX_SLUG_LENGTH: usize = 200;
const MAX_TABLE_IDENT_LEN: usize = 63;
const ATTACHMENT_PREFIX: &str = "attachment:";

fn crockford_value(byte: u8) -> Option<u8> {
    let lower = byte.to_ascii_lowercase();
    CROCKFORD_ALPHABET
        .iter()
        .position(|&candidate| candidate == lower)
        .map(|pos| pos as u8)
}

/// Validates and normalizes a 26-character Crockford Base32 ULID suffix (without prefix).
pub fn normalize_ulid_26(raw: &str) -> Option<String> {
    if raw.len() != ULID_LEN {
        return None;
    }
    let mut normalized = String::with_capacity(ULID_LEN);
    for (index, byte) in raw.bytes().enumerate() {
        let value = crockford_value(byte)?;
        if index == 0 && value > 7 {
            return None;
        }
        normalized.push(CROCKFORD_ALPHABET[value as usize] as char);
    }
    Some(normalized)
}

/// Encodes a 48-bit millisecond timestamp and 80 bits of randomness into
/// a canonical 26-character lowercase Crockford Base32 ULID string.
pub fn encode_ulid_26(timestamp_ms: u64, random: [u8; 10]) -> String {
    let ts = timestamp_ms & ((1u64 << 48) - 1);
    let mut bytes = [0u8; 16];
    bytes[0..6].copy_from_slice(&ts.to_be_bytes()[2..8]);
    bytes[6..16].copy_from_slice(&random);
    let combined = u128::from_be_bytes(bytes);

    let mut encoded = [b'0'; ULID_LEN];
    let mut remaining = combined;
    for slot in encoded.iter_mut().rev() {
        *slot = CROCKFORD_ALPHABET[(remaining & 0x1f) as usize];
        remaining >>= 5;
    }
    std::str::from_utf8(&encoded)
        .expect("ASCII Crockford Base32")
        .to_owned()
}

/// Stable immutable identifier for every entry (`ent_<26-char-ulid>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct EntryId(String);

impl EntryId {
    pub fn new(raw: &str) -> Result<Self, CheckedValueError> {
        let trimmed = raw.trim();
        let Some(ulid_part) = trimmed.strip_prefix(ENTRY_ID_PREFIX) else {
            return Err(CheckedValueError::InvalidEntryId(raw.to_owned()));
        };
        let Some(normalized) = normalize_ulid_26(ulid_part) else {
            return Err(CheckedValueError::InvalidEntryId(raw.to_owned()));
        };
        Ok(Self(format!("{ENTRY_ID_PREFIX}{normalized}")))
    }

    /// Encodes a 48-bit millisecond timestamp and 80 bits of randomness into
    /// a canonical lowercase `ent_<26-char-ulid>`.
    pub fn from_parts(timestamp_ms: u64, random: [u8; 10]) -> Self {
        let encoded = encode_ulid_26(timestamp_ms, random);
        Self(format!("{ENTRY_ID_PREFIX}{encoded}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for EntryId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for EntryId {
    type Err = CheckedValueError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::new(text)
    }
}

impl TryFrom<String> for EntryId {
    type Error = CheckedValueError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<EntryId> for String {
    fn from(entry_id: EntryId) -> Self {
        entry_id.0
    }
}

impl AsRef<str> for EntryId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

fn is_valid_slug_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= MAX_NAME_LENGTH
        && segment
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && segment.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '-' | '_')
        })
}

/// Optional human-readable slug for an entry (e.g. `people/aram-petrosyan`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct EntrySlug(String);

impl EntrySlug {
    pub fn new(raw: &str) -> Result<Self, CheckedValueError> {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.len() > MAX_SLUG_LENGTH
            || !trimmed.split('/').all(is_valid_slug_segment)
        {
            return Err(CheckedValueError::InvalidEntrySlug(raw.to_owned()));
        }
        Ok(Self(trimmed.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for EntrySlug {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for EntrySlug {
    type Err = CheckedValueError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::new(text)
    }
}

impl TryFrom<String> for EntrySlug {
    type Error = CheckedValueError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<EntrySlug> for String {
    fn from(slug: EntrySlug) -> Self {
        slug.0
    }
}

impl AsRef<str> for EntrySlug {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Normalizes an alias or title for entity lookup: lowercased, trimmed, with
/// internal whitespace runs collapsed to a single space.
pub fn normalize_alias(raw: &str) -> String {
    raw.split_whitespace()
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// An entity alias (non-blank, single line, up to 300 characters).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct EntityAlias(String);

impl EntityAlias {
    pub fn new(raw: &str) -> Result<Self, CheckedValueError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(CheckedValueError::Empty("entity alias"));
        }
        if trimmed.contains(['\n', '\r']) {
            return Err(CheckedValueError::MultiLine("entity alias"));
        }
        if trimmed.chars().count() > MAX_LINE_LENGTH {
            return Err(CheckedValueError::TooLong {
                kind: "entity alias",
                limit: MAX_LINE_LENGTH,
            });
        }
        Ok(Self(trimmed.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn normalized(&self) -> String {
        normalize_alias(&self.0)
    }
}

impl fmt::Display for EntityAlias {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for EntityAlias {
    type Err = CheckedValueError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::new(text)
    }
}

impl TryFrom<String> for EntityAlias {
    type Error = CheckedValueError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<EntityAlias> for String {
    fn from(alias: EntityAlias) -> Self {
        alias.0
    }
}

impl AsRef<str> for EntityAlias {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// A field key inside `entries.fields_json` or `TrackedFieldSpec`
/// (`1-64` lowercase letters, digits, `-`, `_`, starting with a letter or digit).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FieldName(String);

impl FieldName {
    pub fn new(raw: &str) -> Result<Self, CheckedValueError> {
        if is_valid_slug_segment(raw) {
            Ok(Self(raw.to_owned()))
        } else {
            Err(CheckedValueError::InvalidFieldName(raw.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for FieldName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for FieldName {
    type Err = CheckedValueError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::new(text)
    }
}

impl TryFrom<String> for FieldName {
    type Error = CheckedValueError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<FieldName> for String {
    fn from(name: FieldName) -> Self {
        name.0
    }
}

impl AsRef<str> for FieldName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// A content-addressed binary attachment reference (`attachment:<64-hex-sha256>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AttachmentRef(String);

impl AttachmentRef {
    pub fn new(raw: &str) -> Result<Self, CheckedValueError> {
        let trimmed = raw.trim();
        let Some(hex) = trimmed.strip_prefix(ATTACHMENT_PREFIX) else {
            return Err(CheckedValueError::InvalidAttachmentRef(raw.to_owned()));
        };
        if hex.len() != 64
            || !hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(CheckedValueError::InvalidAttachmentRef(raw.to_owned()));
        }
        Ok(Self(trimmed.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn sha256_hex(&self) -> &str {
        &self.0[ATTACHMENT_PREFIX.len()..]
    }
}

impl fmt::Display for AttachmentRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for AttachmentRef {
    type Err = CheckedValueError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::new(text)
    }
}

impl TryFrom<String> for AttachmentRef {
    type Error = CheckedValueError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<AttachmentRef> for String {
    fn from(reference: AttachmentRef) -> Self {
        reference.0
    }
}

impl AsRef<str> for AttachmentRef {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_lowercase_identifiers_of_their_own_kind() {
        assert!(ProviderName::new("local_ollama").is_ok());
        assert!(ChannelName::new("anna-phone.2").is_ok());
        for bad in ["", "Anna", "-x", ".x", "a b", "a/b", "ä", &"x".repeat(65)] {
            assert!(ChannelName::new(bad).is_err(), "{bad:?}");
        }
        let parsed: Result<ProviderName, _> = serde_json::from_str("\"Not Valid\"");
        assert!(parsed.is_err());
        assert_eq!(
            serde_json::to_string(&ChannelName::new("t1").unwrap()).unwrap(),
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

    #[test]
    fn v2_checked_types_validate_strictly() {
        let generated = EntryId::from_parts(1_735_000_000_000, [0x42; 10]);
        assert!(generated.as_str().starts_with("ent_"));
        assert_eq!(generated.as_str().len(), 30);
        assert_eq!(EntryId::new(generated.as_str()).unwrap(), generated);
        let upper = format!(
            "ent_{}",
            generated
                .as_str()
                .strip_prefix("ent_")
                .unwrap()
                .to_uppercase()
        );
        assert_eq!(EntryId::new(&upper).unwrap(), generated);

        for bad in [
            "",
            "01arz3ndektsv4rrffq69g5fav",
            "ent_short",
            "ent_80000000000000000000000000", // top bits overflow 128-bit ULID
            "ent_01arz3ndektsv4rrffq69g5fai", // 'i' is not Crockford Base32
            "ent_01arz3ndektsv4rrffq69g5fal", // 'l' is not Crockford Base32
            "ent_01arz3ndektsv4rrffq69g5fao", // 'o' is not Crockford Base32
            "ent_01arz3ndektsv4rrffq69g5fau", // 'u' is not Crockford Base32
        ] {
            assert!(EntryId::new(bad).is_err(), "{bad}");
        }

        assert_eq!(
            EntrySlug::new("people/aram-petrosyan").unwrap().as_str(),
            "people/aram-petrosyan"
        );
        for bad in [
            "",
            "/people/sam",
            "people/sam/",
            "people//sam",
            "../sam",
            "People/Sam",
        ] {
            assert!(EntrySlug::new(bad).is_err(), "{bad}");
        }

        let alias = EntityAlias::new("  Aram   (ATG)  ").unwrap();
        assert_eq!(alias.as_str(), "Aram   (ATG)");
        assert_eq!(alias.normalized(), "aram (atg)");
        assert!(EntityAlias::new("   ").is_err());
        assert!(EntityAlias::new("line1\nline2").is_err());

        assert_eq!(
            FieldName::new("phone_number").unwrap().as_str(),
            "phone_number"
        );
        for bad in ["", "Phone", "_phone", "a.b", "a b"] {
            assert!(FieldName::new(bad).is_err(), "{bad}");
        }

        let hex = "a".repeat(64);
        let attachment = AttachmentRef::new(&format!("attachment:{hex}")).unwrap();
        assert_eq!(attachment.sha256_hex(), hex);
        for bad in [
            "attachment:",
            &format!("attachment:{}", "A".repeat(64)),
            &format!("attachment:{}", "a".repeat(63)),
            &format!("sha256:{}", "a".repeat(64)),
        ] {
            assert!(AttachmentRef::new(bad).is_err(), "{bad}");
        }

        let chg = ChangeSetId::from_parts(1_735_000_000_000, [0x33; 10]);
        assert!(chg.as_str().starts_with("chg_"));
        assert_eq!(chg.as_str().len(), 30);
        assert_eq!(ChangeSetId::new(chg.as_str()).unwrap(), chg);
        assert!(ChangeSetId::new("ent_01arz3ndektsv4rrffq69g5fav").is_err());

        let temp = TempRef::new("$new_person_1").unwrap();
        assert_eq!(temp.as_str(), "$new_person_1");
        for bad in ["", "$", "$1abc", "$New", "$a b", "new_person_1"] {
            assert!(TempRef::new(bad).is_err(), "{bad}");
        }

        let trg = TriggerId::from_parts(1_735_000_000_000, [0x44; 10]);
        assert!(trg.as_str().starts_with("trg_"));
        assert_eq!(trg.as_str().len(), 30);
        assert_eq!(TriggerId::new(trg.as_str()).unwrap(), trg);
        assert!(TriggerId::new("row_01arz3ndektsv4rrffq69g5fav").is_err());
    }
}

/// Stable immutable identifier for a unified trigger (`trg_<26-char-ulid>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct TriggerId(String);

impl TriggerId {
    pub fn new(raw: &str) -> Result<Self, CheckedValueError> {
        let trimmed = raw.trim();
        let Some(ulid_part) = trimmed.strip_prefix(TRIGGER_ID_PREFIX) else {
            return Err(CheckedValueError::InvalidTriggerId(raw.to_owned()));
        };
        let Some(normalized) = normalize_ulid_26(ulid_part) else {
            return Err(CheckedValueError::InvalidTriggerId(raw.to_owned()));
        };
        Ok(Self(format!("{TRIGGER_ID_PREFIX}{normalized}")))
    }

    pub fn from_parts(timestamp_ms: u64, random: [u8; 10]) -> Self {
        let encoded = encode_ulid_26(timestamp_ms, random);
        Self(format!("{TRIGGER_ID_PREFIX}{encoded}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TriggerId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for TriggerId {
    type Err = CheckedValueError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::new(text)
    }
}

impl TryFrom<String> for TriggerId {
    type Error = CheckedValueError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<TriggerId> for String {
    fn from(id: TriggerId) -> Self {
        id.0
    }
}

impl AsRef<str> for TriggerId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Stable immutable identifier for a `ChangeSet` (`chg_<26-char-ulid>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ChangeSetId(String);

impl ChangeSetId {
    pub fn new(raw: &str) -> Result<Self, CheckedValueError> {
        let trimmed = raw.trim();
        let Some(ulid_part) = trimmed.strip_prefix(CHANGESET_ID_PREFIX) else {
            return Err(CheckedValueError::InvalidChangeSetId(raw.to_owned()));
        };
        let Some(normalized) = normalize_ulid_26(ulid_part) else {
            return Err(CheckedValueError::InvalidChangeSetId(raw.to_owned()));
        };
        Ok(Self(format!("{CHANGESET_ID_PREFIX}{normalized}")))
    }

    pub fn from_parts(timestamp_ms: u64, random: [u8; 10]) -> Self {
        let encoded = encode_ulid_26(timestamp_ms, random);
        Self(format!("{CHANGESET_ID_PREFIX}{encoded}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ChangeSetId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for ChangeSetId {
    type Err = CheckedValueError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::new(text)
    }
}

impl TryFrom<String> for ChangeSetId {
    type Error = CheckedValueError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<ChangeSetId> for String {
    fn from(id: ChangeSetId) -> Self {
        id.0
    }
}

impl AsRef<str> for ChangeSetId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Stable identifier for a table row (`row_<26-char-ulid>` Crockford Base32).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RowId(String);

impl RowId {
    pub fn new(raw: &str) -> Result<Self, CheckedValueError> {
        let trimmed = raw.trim();
        let Some(ulid_part) = trimmed.strip_prefix(ROW_ID_PREFIX) else {
            return Err(CheckedValueError::InvalidRowId(raw.to_owned()));
        };
        let Some(normalized) = normalize_ulid_26(ulid_part) else {
            return Err(CheckedValueError::InvalidRowId(raw.to_owned()));
        };
        Ok(Self(format!("{ROW_ID_PREFIX}{normalized}")))
    }

    pub fn from_parts(timestamp_ms: u64, random: [u8; 10]) -> Self {
        let encoded = encode_ulid_26(timestamp_ms, random);
        Self(format!("{ROW_ID_PREFIX}{encoded}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RowId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for RowId {
    type Err = CheckedValueError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::new(text)
    }
}

impl TryFrom<String> for RowId {
    type Error = CheckedValueError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<RowId> for String {
    fn from(id: RowId) -> Self {
        id.0
    }
}

impl AsRef<str> for RowId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Complete list of SQLite reserved keywords + SQLite special rowid aliases,
/// sorted uppercase for binary search.
const SQLITE_RESERVED_KEYWORDS: &[&str] = &[
    "ABORT",
    "ACTION",
    "ADD",
    "AFTER",
    "ALL",
    "ALTER",
    "ALWAYS",
    "ANALYZE",
    "AND",
    "AS",
    "ASC",
    "ATTACH",
    "AUTOINCREMENT",
    "BEFORE",
    "BEGIN",
    "BETWEEN",
    "BY",
    "CASCADE",
    "CASE",
    "CAST",
    "CHECK",
    "COLLATE",
    "COLUMN",
    "COMMIT",
    "CONFLICT",
    "CONSTRAINT",
    "CREATE",
    "CROSS",
    "CURRENT",
    "CURRENT_DATE",
    "CURRENT_TIME",
    "CURRENT_TIMESTAMP",
    "DATABASE",
    "DEFAULT",
    "DEFERRABLE",
    "DEFERRED",
    "DELETE",
    "DESC",
    "DETACH",
    "DISTINCT",
    "DO",
    "DROP",
    "EACH",
    "ELSE",
    "END",
    "ESCAPE",
    "EXCEPT",
    "EXCLUDE",
    "EXCLUSIVE",
    "EXISTS",
    "EXPLAIN",
    "FAIL",
    "FALSE",
    "FILTER",
    "FIRST",
    "FOLLOWING",
    "FOR",
    "FOREIGN",
    "FROM",
    "FULL",
    "GENERATED",
    "GLOB",
    "GROUP",
    "GROUPS",
    "HAVING",
    "IF",
    "IGNORE",
    "IMMEDIATE",
    "IN",
    "INDEX",
    "INDEXED",
    "INITIALLY",
    "INNER",
    "INSERT",
    "INSTEAD",
    "INTERSECT",
    "INTO",
    "IS",
    "ISNULL",
    "JOIN",
    "KEY",
    "LAST",
    "LEFT",
    "LIKE",
    "LIMIT",
    "MATCH",
    "MATERIALIZED",
    "NATURAL",
    "NO",
    "NOT",
    "NOTHING",
    "NOTNULL",
    "NULL",
    "NULLS",
    "OF",
    "OFFSET",
    "OID",
    "ON",
    "OR",
    "ORDER",
    "OTHERS",
    "OUTER",
    "OVER",
    "PARTITION",
    "PLAN",
    "PRAGMA",
    "PRECEDING",
    "PRIMARY",
    "QUERY",
    "RAISE",
    "RANGE",
    "RECURSIVE",
    "REFERENCES",
    "REGEXP",
    "REINDEX",
    "RELEASE",
    "RENAME",
    "REPLACE",
    "RESTRICT",
    "RETURNING",
    "RIGHT",
    "ROLLBACK",
    "ROW",
    "ROWID",
    "ROWS",
    "SAVEPOINT",
    "SELECT",
    "SET",
    "TABLE",
    "TEMP",
    "TEMPORARY",
    "THEN",
    "TIES",
    "TO",
    "TRANSACTION",
    "TRIGGER",
    "TRUE",
    "UNBOUNDED",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "USING",
    "VACUUM",
    "VALUES",
    "VIEW",
    "VIRTUAL",
    "WHEN",
    "WHERE",
    "WINDOW",
    "WITH",
    "WITHOUT",
];

pub fn is_sqlite_reserved_keyword(ident: &str) -> bool {
    let upper = ident.to_ascii_uppercase();
    SQLITE_RESERVED_KEYWORDS
        .binary_search(&upper.as_str())
        .is_ok()
}

/// Checked relational table slug (`^[a-z][a-z0-9_-]{0,62}$`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct TableSlug(String);

impl TableSlug {
    pub fn new(raw: &str) -> Result<Self, CheckedValueError> {
        let bytes = raw.as_bytes();
        let valid = !bytes.is_empty()
            && bytes.len() <= MAX_TABLE_IDENT_LEN
            && bytes[0].is_ascii_lowercase()
            && bytes[1..]
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'));
        if valid {
            Ok(Self(raw.to_owned()))
        } else {
            Err(CheckedValueError::InvalidTableSlug(raw.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Physical SQLite table name (`tbl_<slug_underscored>`).
    pub fn sql_table_name(&self) -> String {
        format!("tbl_{}", self.0.replace('-', "_"))
    }

    /// Quoted physical SQLite table name (`"tbl_<slug_underscored>"`).
    pub fn quoted_sql_table_name(&self) -> String {
        format!("\"{}\"", self.sql_table_name())
    }
}

impl fmt::Display for TableSlug {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for TableSlug {
    type Err = CheckedValueError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::new(text)
    }
}

impl TryFrom<String> for TableSlug {
    type Error = CheckedValueError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<TableSlug> for String {
    fn from(slug: TableSlug) -> Self {
        slug.0
    }
}

impl AsRef<str> for TableSlug {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Checked user column name (`^[a-z][a-z0-9_]{0,62}$`, rejecting `_`-prefixed
/// system columns and SQLite reserved keywords).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ColumnName(String);

impl ColumnName {
    pub fn new(raw: &str) -> Result<Self, CheckedValueError> {
        if raw.is_empty() {
            return Err(CheckedValueError::InvalidColumnName {
                name: raw.to_owned(),
                reason: "column name cannot be empty",
            });
        }
        if raw.starts_with('_') {
            return Err(CheckedValueError::InvalidColumnName {
                name: raw.to_owned(),
                reason: "`_`-prefixed names are reserved for system columns",
            });
        }
        let bytes = raw.as_bytes();
        if bytes.len() > MAX_TABLE_IDENT_LEN {
            return Err(CheckedValueError::InvalidColumnName {
                name: raw.to_owned(),
                reason: "column name exceeds 63 characters",
            });
        }
        if !bytes[0].is_ascii_lowercase() {
            return Err(CheckedValueError::InvalidColumnName {
                name: raw.to_owned(),
                reason: "column name must start with a lowercase ASCII letter a-z",
            });
        }
        if !bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
        {
            return Err(CheckedValueError::InvalidColumnName {
                name: raw.to_owned(),
                reason: "column name may only contain lowercase ASCII letters, digits, and `_`",
            });
        }
        if is_sqlite_reserved_keyword(raw) {
            return Err(CheckedValueError::InvalidColumnName {
                name: raw.to_owned(),
                reason: "SQLite reserved keyword cannot be used as a column name",
            });
        }
        Ok(Self(raw.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn sql_ident(&self) -> String {
        format!("\"{}\"", self.0)
    }

    /// Auxiliary SQL column storing the currency code for a `Money` column.
    pub fn currency_sql_col(&self) -> String {
        format!("_curr_{}", self.0)
    }

    pub fn currency_sql_ident(&self) -> String {
        format!("\"{}\"", self.currency_sql_col())
    }
}

impl fmt::Display for ColumnName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for ColumnName {
    type Err = CheckedValueError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::new(text)
    }
}

impl TryFrom<String> for ColumnName {
    type Error = CheckedValueError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<ColumnName> for String {
    fn from(name: ColumnName) -> Self {
        name.0
    }
}

impl AsRef<str> for ColumnName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Symbolic intra-bundle reference (`$<lowercase-ident>`, e.g. `$new_person_1`)
/// resolved atomically inside a single `ChangeSet` commit.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct TempRef(String);

impl TempRef {
    pub fn new(raw: &str) -> Result<Self, CheckedValueError> {
        let trimmed = raw.trim();
        let Some(rest) = trimmed.strip_prefix('$') else {
            return Err(CheckedValueError::InvalidTempRef(raw.to_owned()));
        };
        let bytes = rest.as_bytes();
        let valid = !bytes.is_empty()
            && bytes.len() <= MAX_TABLE_IDENT_LEN
            && bytes[0].is_ascii_lowercase()
            && bytes[1..]
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'));
        if valid {
            Ok(Self(trimmed.to_owned()))
        } else {
            Err(CheckedValueError::InvalidTempRef(raw.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TempRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for TempRef {
    type Err = CheckedValueError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::new(text)
    }
}

impl TryFrom<String> for TempRef {
    type Error = CheckedValueError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl From<TempRef> for String {
    fn from(temp_ref: TempRef) -> Self {
        temp_ref.0
    }
}

impl AsRef<str> for TempRef {
    fn as_ref(&self) -> &str {
        &self.0
    }
}
