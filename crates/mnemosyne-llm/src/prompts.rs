//! Shared prompt helpers: owner instruction appending, per-call random nonces,
//! and tolerant JSON answer extraction for `capture.rs` and `analyze.rs`.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::error::LlmError;

/// The owner's own instructions, after a prompt's built-in rules, which
/// they cannot set aside.
pub fn with_owner_instructions(prompt: String, instructions: Option<&str>) -> String {
    match instructions.map(str::trim).filter(|text| !text.is_empty()) {
        Some(text) => format!(
            "{prompt}\n\nThe owner's own instructions follow. Follow them wherever they do not conflict with the rules above, which always hold:\n{text}"
        ),
        None => prompt,
    }
}

/// Finds the first JSON object in `raw_output` that has `required_key` and
/// decodes it. Tolerates code fences and prose around the object without
/// guessing at brace positions.
pub(crate) fn parse_json_answer<T: DeserializeOwned>(
    raw_output: &str,
    required_key: &str,
) -> Result<T, LlmError> {
    let invalid = |reason: String| LlmError::InvalidOutput {
        reason,
        raw_output: raw_output.to_owned(),
    };
    let mut last_error = format!("no JSON object with `{required_key}` found");
    for (offset, _) in raw_output.match_indices('{') {
        let mut stream =
            serde_json::Deserializer::from_str(&raw_output[offset..]).into_iter::<Value>();
        let Some(Ok(value)) = stream.next() else {
            continue;
        };
        if value.get(required_key).is_none() {
            continue;
        }
        match serde_json::from_value(value) {
            Ok(parsed) => return Ok(parsed),
            Err(error) => last_error = format!("answer does not match the contract: {error}"),
        }
    }
    Err(invalid(last_error))
}

pub(crate) fn fresh_nonce() -> String {
    let mut hasher = RandomState::new().build_hasher();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    hasher.write_u128(nanos);
    format!("{:012x}", hasher.finish() & 0xffff_ffff_ffff)
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Debug, Deserialize, PartialEq)]
    struct SampleAnswer {
        items: Vec<String>,
    }

    #[test]
    fn with_owner_instructions_trims_and_ignores_blank() {
        assert_eq!(with_owner_instructions("base".to_owned(), None), "base");
        assert_eq!(
            with_owner_instructions("base".to_owned(), Some("   ")),
            "base"
        );
        let combined = with_owner_instructions("base".to_owned(), Some("  Be concise.  "));
        assert!(combined.starts_with("base\n\n"));
        assert!(combined.ends_with("always hold:\nBe concise."));
    }

    #[test]
    fn parse_json_answer_tolerates_prose_and_code_fences() {
        let raw = "Sure {not json}\n```json\n{\"items\": [\"one\"]}\n```";
        let parsed: SampleAnswer = parse_json_answer(raw, "items").unwrap();
        assert_eq!(
            parsed,
            SampleAnswer {
                items: vec!["one".to_owned()]
            }
        );

        let err = parse_json_answer::<SampleAnswer>("no json here", "items").unwrap_err();
        assert!(matches!(err, LlmError::InvalidOutput { .. }));
    }

    #[test]
    fn fresh_nonce_is_12_hex_chars() {
        let nonce = fresh_nonce();
        assert_eq!(nonce.len(), 12);
        assert!(nonce.chars().all(|ch| ch.is_ascii_hexdigit()));
    }
}
