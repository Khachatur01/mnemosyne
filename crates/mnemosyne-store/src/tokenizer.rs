use std::collections::BTreeMap;

use serde_json::Value;

const TITLE_WEIGHT: f64 = 2.5;
const ALIAS_WEIGHT: f64 = 2.0;
const TYPE_WEIGHT: f64 = 1.5;
const FIELD_WEIGHT: f64 = 1.5;
const BODY_WEIGHT: f64 = 1.0;

const STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "but", "by", "for", "from", "had", "has", "have",
    "in", "into", "is", "it", "its", "not", "of", "on", "or", "that", "the", "their", "then",
    "there", "these", "this", "to", "was", "were", "will", "with",
];

/// Tokenizes free text into normalized lowercase alphanumeric terms suitable
/// for BM25 indexing and querying.
pub fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();

    for character in text.chars() {
        if character.is_alphanumeric() {
            for lower in character.to_lowercase() {
                current.push(lower);
            }
        } else if !current.is_empty() {
            push_if_meaningful(&mut tokens, &mut current);
        }
    }
    if !current.is_empty() {
        push_if_meaningful(&mut tokens, &mut current);
    }
    tokens
}

fn push_if_meaningful(tokens: &mut Vec<String>, candidate: &mut String) {
    let char_count = candidate.chars().count();
    if char_count >= 2 && STOPWORDS.binary_search(&candidate.as_str()).is_err() {
        tokens.push(std::mem::take(candidate));
    } else {
        candidate.clear();
    }
}

/// Computes the document's token length and weighted per-term frequencies across
/// title, aliases, entry type, custom fields, and body.
pub fn weighted_term_frequencies(
    title: &str,
    entry_type: &str,
    aliases: &[String],
    fields: &BTreeMap<String, Value>,
    body: &str,
) -> (usize, BTreeMap<String, f64>) {
    let mut frequencies = BTreeMap::new();
    let mut token_count = 0usize;

    for term in tokenize(title) {
        *frequencies.entry(term).or_insert(0.0) += TITLE_WEIGHT;
        token_count += 1;
    }
    for alias in aliases {
        for term in tokenize(alias) {
            *frequencies.entry(term).or_insert(0.0) += ALIAS_WEIGHT;
            token_count += 1;
        }
    }
    for term in tokenize(entry_type) {
        *frequencies.entry(term).or_insert(0.0) += TYPE_WEIGHT;
    }
    for value in fields.values() {
        add_json_value_terms(value, &mut frequencies, &mut token_count);
    }
    for term in tokenize(body) {
        *frequencies.entry(term).or_insert(0.0) += BODY_WEIGHT;
        token_count += 1;
    }

    (token_count.max(1), frequencies)
}

fn add_json_value_terms(
    value: &Value,
    frequencies: &mut BTreeMap<String, f64>,
    token_count: &mut usize,
) {
    match value {
        Value::String(text) => {
            for term in tokenize(text) {
                *frequencies.entry(term).or_insert(0.0) += FIELD_WEIGHT;
                *token_count += 1;
            }
        }
        Value::Number(number) => {
            for term in tokenize(&number.to_string()) {
                *frequencies.entry(term).or_insert(0.0) += FIELD_WEIGHT;
                *token_count += 1;
            }
        }
        Value::Array(items) => {
            for item in items {
                add_json_value_terms(item, frequencies, token_count);
            }
        }
        Value::Object(map) => {
            for nested in map.values() {
                add_json_value_terms(nested, frequencies, token_count);
            }
        }
        Value::Null | Value::Bool(_) => {}
    }
}

/// Builds a compact single-line preview snippet from an entry body.
pub fn build_snippet(body: &str, max_chars: usize) -> String {
    let collapsed: String = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let mut truncated: String = collapsed.chars().take(max_chars).collect();
        truncated.push('…');
        truncated
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopwords_remain_sorted_for_binary_search() {
        for window in STOPWORDS.windows(2) {
            assert!(
                window[0] < window[1],
                "STOPWORDS out of order: {} >= {}",
                window[0],
                window[1]
            );
        }
    }

    #[test]
    fn tokenizes_and_filters_noise() {
        let tokens =
            tokenize("Send the Q4 report to [[ent_01arz3ndektsv4rrffq69g5fav]] by 2027-01-15!");
        assert_eq!(
            tokens,
            [
                "send",
                "q4",
                "report",
                "ent",
                "01arz3ndektsv4rrffq69g5fav",
                "2027",
                "01",
                "15"
            ]
        );
    }
}
