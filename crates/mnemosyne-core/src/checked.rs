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
const ULID_LEN: usize = 26;
const MAX_SLUG_LENGTH: usize = 200;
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
    }
}
