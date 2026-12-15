use std::collections::BTreeMap;

const TITLE_WEIGHT: f64 = 2.5;
const TYPE_WEIGHT: f64 = 1.5;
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
/// title, entry type, and body.
pub fn weighted_term_frequencies(
    title: Option<&str>,
    entry_type: &str,
    body: &str,
) -> (usize, BTreeMap<String, f64>) {
    let mut frequencies = BTreeMap::new();
    let mut token_count = 0usize;

    if let Some(title_text) = title {
        for term in tokenize(title_text) {
            *frequencies.entry(term).or_insert(0.0) += TITLE_WEIGHT;
            token_count += 1;
        }
    }
    for term in tokenize(entry_type) {
        *frequencies.entry(term).or_insert(0.0) += TYPE_WEIGHT;
    }
    for term in tokenize(body) {
        *frequencies.entry(term).or_insert(0.0) += BODY_WEIGHT;
        token_count += 1;
    }

    (token_count.max(1), frequencies)
}

/// Canonicalizes a wikilink target so `[[people/sam]]`, `[[./people/sam.md]]`,
/// and `EntryPath("people/sam.md")` resolve to the same graph key `"people/sam"`.
pub fn normalize_link_target(raw_target: &str) -> String {
    let trimmed = raw_target
        .trim()
        .trim_start_matches("./")
        .trim_start_matches('/');
    trimmed.strip_suffix(".md").unwrap_or(trimmed).to_owned()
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
        let tokens = tokenize("Send the Q4 report to [[people/sam]] by 2027-01-15!");
        assert_eq!(
            tokens,
            ["send", "q4", "report", "people", "sam", "2027", "01", "15"]
        );
    }

    #[test]
    fn normalizes_wikilinks_and_markdown_paths() {
        assert_eq!(normalize_link_target("people/sam"), "people/sam");
        assert_eq!(normalize_link_target("people/sam.md"), "people/sam");
        assert_eq!(normalize_link_target("./people/sam.md"), "people/sam");
    }
}
