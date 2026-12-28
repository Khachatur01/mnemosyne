//! Field keys and slug helper kept for compatibility until M3 replaces
//! legacy proposals with `ChangeSet`s.

pub mod keys {
    pub const ATTRIBUTION: &str = "attribution";
    pub const DUE: &str = "due";
    pub const REMIND: &str = "remind";
    pub const REMIND_UNTIL: &str = "remind_until";
    pub const TARGET_PATH: &str = "x-target-path";
    pub const REVIEWED_BY: &str = "reviewed_by";
    pub const QUOTES: &str = "quotes";
    pub const SPEAKER: &str = "speaker";
    pub const CONFIDENCE: &str = "confidence";
    pub const EXTRACTED_BY: &str = "extracted_by";
    pub const CONFLICTS_WITH: &str = "conflicts_with";
    pub const CONTESTED_BY: &str = "contested_by";
    pub const REFINES: &str = "refines";
    pub const COMPLETED: &str = "completed";
    pub const ASSIGNEE: &str = "assignee";
    pub const CONFLICT_CHECK: &str = "conflict_check";
}

pub const RESERVED_KEYS: [&str; 6] = [
    "type",
    "title",
    "status",
    "stale_after",
    "sources",
    "author",
];

const MAX_SLUG_CHARS: usize = 48;

/// Lowercase slug keeping letters and digits of any script.
pub fn slugify(title: &str) -> String {
    let mut slug = String::new();
    let mut char_count = 0usize;
    let mut previous_was_dash = false;
    for character in title.chars() {
        if character.is_alphanumeric() {
            for lowered in character.to_lowercase() {
                slug.push(lowered);
                char_count += 1;
            }
            previous_was_dash = false;
        } else if !slug.is_empty() && !previous_was_dash {
            slug.push('-');
            char_count += 1;
            previous_was_dash = true;
        }
        if char_count >= MAX_SLUG_CHARS {
            break;
        }
    }
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "entry".to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_keep_non_latin_letters() {
        assert_eq!(slugify("Send the Q4 report!"), "send-the-q4-report");
        assert_eq!(slugify("Հանդիպում Արամի հետ"), "հանդիպում-արամի-հետ");
        assert_eq!(slugify("?!"), "entry");
        assert!(slugify(&"long ".repeat(40)).chars().count() <= MAX_SLUG_CHARS);
    }
}
