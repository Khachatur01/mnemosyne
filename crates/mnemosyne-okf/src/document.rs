use std::collections::BTreeMap;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_yaml_ng::Value;

use crate::error::OkfError;

const FENCE: &str = "---";

/// The frontmatter fields the service understands. Everything else is kept in
/// `extra` and written back as it was read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Frontmatter {
    #[serde(rename = "type")]
    pub entry_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_after: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Frontmatter {
    pub fn new(entry_type: impl Into<String>) -> Self {
        Self {
            entry_type: entry_type.into(),
            title: None,
            status: None,
            stale_after: None,
            sources: Vec::new(),
            author: None,
            extra: BTreeMap::new(),
        }
    }
}

/// One OKF file: frontmatter plus the Markdown body.
#[derive(Debug, Clone, PartialEq)]
pub struct Document {
    pub frontmatter: Frontmatter,
    pub body: String,
}

impl Document {
    pub fn new(frontmatter: Frontmatter, body: impl Into<String>) -> Self {
        Self {
            frontmatter,
            body: body.into(),
        }
    }

    pub fn parse(text: &str) -> Result<Self, OkfError> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let after_open = strip_fence_line(text).ok_or(OkfError::MissingFrontmatter)?;
        let (yaml, body) = split_at_closing_fence(after_open)?;
        // Without a `type` the file is not an OKF entry (a README, say).
        let value: Value = serde_yaml_ng::from_str(yaml)?;
        match value.get("type") {
            Some(Value::String(entry_type)) if !entry_type.trim().is_empty() => {}
            _ => return Err(OkfError::MissingType),
        }
        let frontmatter: Frontmatter = serde_yaml_ng::from_value(value)?;
        Ok(Self {
            frontmatter,
            body: body.to_owned(),
        })
    }

    pub fn render(&self) -> Result<String, OkfError> {
        let yaml = serde_yaml_ng::to_string(&self.frontmatter)?;
        Ok(format!("{FENCE}\n{yaml}{FENCE}\n{}", self.body))
    }
}

/// Returns the text after an opening `---` line, or `None` if there is none.
fn strip_fence_line(text: &str) -> Option<&str> {
    let rest = text.strip_prefix(FENCE)?;
    rest.strip_prefix("\r\n")
        .or_else(|| rest.strip_prefix('\n'))
}

fn split_at_closing_fence(text: &str) -> Result<(&str, &str), OkfError> {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == FENCE {
            let yaml = &text[..offset];
            let body = &text[offset + line.len()..];
            return Ok((yaml, body));
        }
        offset += line.len();
    }
    Err(OkfError::UnterminatedFrontmatter)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "---\n\
type: commitment\n\
title: Send the report\n\
status: active\n\
stale_after: 2027-01-31\n\
sources:\n\
- telegram:chat-42/message-9\n\
author: me\n\
x-due: 2027-01-15\n\
---\n\
Send it to [[people/sam]].\n";

    #[test]
    fn parses_known_and_extra_fields() {
        let document = Document::parse(SAMPLE).unwrap();
        let frontmatter = &document.frontmatter;
        assert_eq!(frontmatter.entry_type, "commitment");
        assert_eq!(frontmatter.status.as_deref(), Some("active"));
        assert_eq!(
            frontmatter.stale_after,
            NaiveDate::from_ymd_opt(2027, 1, 31)
        );
        assert_eq!(frontmatter.sources, ["telegram:chat-42/message-9"]);
        assert!(frontmatter.extra.contains_key("x-due"));
        assert_eq!(document.body, "Send it to [[people/sam]].\n");
    }

    #[test]
    fn render_then_parse_gives_the_same_document() {
        let document = Document::parse(SAMPLE).unwrap();
        let reparsed = Document::parse(&document.render().unwrap()).unwrap();
        assert_eq!(reparsed, document);
    }

    #[test]
    fn unknown_keys_survive_a_round_trip() {
        let document = Document::parse(SAMPLE).unwrap();
        assert!(document.render().unwrap().contains("x-due"));
    }

    #[test]
    fn crlf_line_endings_are_accepted() {
        let crlf = SAMPLE.replace('\n', "\r\n");
        assert_eq!(
            Document::parse(&crlf).unwrap().frontmatter.entry_type,
            "commitment"
        );
    }

    #[test]
    fn a_file_without_frontmatter_is_not_an_entry() {
        assert!(matches!(
            Document::parse("# Just a readme\n"),
            Err(OkfError::MissingFrontmatter)
        ));
    }

    #[test]
    fn a_file_without_a_type_is_not_an_entry() {
        assert!(matches!(
            Document::parse("---\ntitle: x\n---\nbody\n"),
            Err(OkfError::MissingType)
        ));
    }

    #[test]
    fn an_unclosed_block_is_reported() {
        assert!(matches!(
            Document::parse("---\ntype: note\nbody\n"),
            Err(OkfError::UnterminatedFrontmatter)
        ));
    }

    #[test]
    fn a_body_may_contain_horizontal_rules() {
        let document = Document::parse("---\ntype: note\n---\nabove\n---\nbelow\n").unwrap();
        assert_eq!(document.body, "above\n---\nbelow\n");
    }

    #[test]
    fn blank_type_is_rejected() {
        assert!(matches!(
            Document::parse("---\ntype: \"   \"\n---\nbody\n"),
            Err(OkfError::MissingType)
        ));
    }

    mod properties {
        use proptest::prelude::*;

        use super::*;

        fn arbitrary_date() -> impl Strategy<Value = NaiveDate> {
            (1970i32..2100i32, 1u32..=12u32, 1u32..=28u32)
                .prop_map(|(year, month, day)| NaiveDate::from_ymd_opt(year, month, day).unwrap())
        }

        fn arbitrary_document() -> impl Strategy<Value = Document> {
            (
                "[a-z][a-z0-9_-]{0,20}",
                proptest::option::of("[^\0]{1,60}"),
                proptest::option::of("(inbox|active|contested|stale|archived)"),
                proptest::option::of(arbitrary_date()),
                proptest::collection::vec("[^\0\r\n]{1,40}", 0..4),
                proptest::option::of("[a-z0-9_@.-]{1,30}"),
                proptest::collection::btree_map(
                    "x-[a-z][a-z0-9_-]{0,15}",
                    "[^\0]{0,40}".prop_map(Value::String),
                    0..5,
                ),
                "[^\0]{0,200}",
            )
                .prop_map(
                    |(entry_type, title, status, stale_after, sources, author, extra, body)| {
                        Document {
                            frontmatter: Frontmatter {
                                entry_type,
                                title,
                                status,
                                stale_after,
                                sources,
                                author,
                                extra,
                            },
                            body,
                        }
                    },
                )
        }

        proptest! {
            #[test]
            fn arbitrary_documents_round_trip(document in arbitrary_document()) {
                let rendered = document.render().unwrap();
                let parsed = Document::parse(&rendered).unwrap();
                prop_assert_eq!(parsed, document);
            }
        }
    }
}
