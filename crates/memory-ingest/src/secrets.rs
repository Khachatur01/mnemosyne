//! Refuses text that carries credentials: once committed, a secret stays in
//! git history until an explicit hard-forget rewrite.

const TOKEN_PREFIXES: [(&str, &str, usize); 9] = [
    ("sk-ant-", "Anthropic API key", 20),
    ("sk-proj-", "OpenAI API key", 20),
    ("ghp_", "GitHub token", 30),
    ("github_pat_", "GitHub token", 30),
    ("glpat-", "GitLab token", 20),
    ("xoxb-", "Slack token", 20),
    ("xoxp-", "Slack token", 20),
    ("AKIA", "AWS access key", 16),
    ("AIza", "Google API key", 35),
];

/// Names the kind of the first secret found in `text`, if any.
pub fn find_secret(text: &str) -> Option<&'static str> {
    if text.contains("-----BEGIN") && text.contains("PRIVATE KEY-----") {
        return Some("private key");
    }
    for (prefix, kind, min_tail_length) in TOKEN_PREFIXES {
        for (offset, _) in text.match_indices(prefix) {
            let preceded_by_word = text[..offset]
                .chars()
                .next_back()
                .is_some_and(|character| character.is_alphanumeric() || character == '_');
            if preceded_by_word {
                continue;
            }
            let tail_length = text[offset + prefix.len()..]
                .chars()
                .take_while(|character| {
                    character.is_ascii_alphanumeric() || *character == '-' || *character == '_'
                })
                .count();
            if tail_length >= min_tail_length {
                return Some(kind);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_common_credentials() {
        assert_eq!(
            find_secret("key: sk-ant-api03-abcdefghijklmnopqrstuvwxyz"),
            Some("Anthropic API key")
        );
        assert_eq!(
            find_secret("AKIAIOSFODNN7EXAMPLE in config"),
            Some("AWS access key")
        );
        assert_eq!(
            find_secret("-----BEGIN OPENSSH PRIVATE KEY-----\nabc"),
            Some("private key")
        );
    }

    #[test]
    fn ignores_prose_and_short_matches() {
        assert_eq!(find_secret("Ask about sk-ant- prefixes"), None);
        assert_eq!(find_secret("the TASKIA project"), None);
        assert_eq!(find_secret("ghp_short"), None);
    }
}
